use crate::state::layout::Layout;
use crate::state::storage::StorageManager;
use miette::Result;
use owo_colors::{OwoColorize, Stream};
use std::path::Path;

use super::diagnostic::{
    ChainBreakKind, VerifyChainBreakJson, VerifyChainDimensionJson, VerifyChainHeadJson,
    VerifyCheckpointJson, VerifyNotCheckedJson, VerifyOtherOriginsJson, VerifySignatureTrustJson,
    VerifySignaturesDimensionJson, VerifySignaturesJson, cap_sorted_breaks,
    cap_sorted_damaged_samples, cap_sorted_invalid_samples, diagnostic_schema_version,
    signature_assurance, verify_signatures_kind,
};

// 0262: public command-barrel names stay `crate::commands::verify::…`.
use crate::verify::signatures::{ForeignCheck, ForeignTally, check_foreign_entry};

pub use crate::verify::signatures::{
    SigEntryClass, SigEntryStream, SignatureAggregateCounts, class_for_sig_entry,
    enumerate_invalid_ledger_entries, enumerate_invalid_ledger_entries_with_policy,
    sig_entry_stream, tally_signature_classes,
};

/// Human summary line with gated colour (`Stream::Stdout` — lands on
/// `cli_summary` info! → stdout). Used by production emit and colour-gate tests.
pub(crate) fn format_summary_line_colored(counts: &SignatureAggregateCounts) -> String {
    let invalid = if counts.invalid > 0 {
        counts
            .invalid
            .if_supports_color(Stream::Stdout, |s| s.red())
            .to_string()
    } else {
        counts.invalid.to_string()
    };
    format!(
        "\nSignature verification summary: {} valid, {} invalid, {} skipped, {} federated-skip.",
        counts
            .valid
            .if_supports_color(Stream::Stdout, |s| s.green()),
        invalid,
        counts
            .skipped
            .if_supports_color(Stream::Stdout, |s| s.yellow()),
        counts.federated_skip
    )
}

/// 0841: checks one entry of another origin, counts it, and names a damaged one
/// on stderr with the device it came from.
fn check_and_report_foreign(
    entry: &crate::ledger::types::LedgerEntry,
    tally: &mut ForeignTally,
) -> SigEntryClass {
    let check = check_foreign_entry(entry);
    tally.add(check);
    // Another machine chose the id, so it is cut by characters.
    let short: String = entry.tx_id.chars().take(8).collect();
    match check {
        ForeignCheck::Verified => {
            tracing::debug!(target: "cli_summary", "  [VALID (synced)] TX {}", short.escape_debug());
            SigEntryClass::Valid
        }
        ForeignCheck::Damaged => {
            eprintln!(
                "  [{}] TX {} signature verification FAILED! It came by sync from device {}; this machine cannot sign it again.",
                "INVALID".if_supports_color(Stream::Stderr, |s| s.red()),
                short.escape_debug(),
                entry
                    .trace_id
                    .as_deref()
                    .unwrap_or("unknown")
                    .escape_debug()
            );
            SigEntryClass::Invalid
        }
        ForeignCheck::Unsigned
        | ForeignCheck::AuthorNotKept
        | ForeignCheck::LinkedProject
        | ForeignCheck::OtherOrigin => SigEntryClass::Federated,
    }
}

/// Success line for signature verify — gated on `Stream::Stdout` (cli_summary info!).
pub fn format_signature_success_line_colored() -> String {
    use owo_colors::{OwoColorize, Stream, Style};
    "All signature validations passed successfully!"
        .if_supports_color(Stream::Stdout, |s| s.style(Style::new().green().bold()))
        .to_string()
}

/// Signatures-only completion line. `unknown_key == 0` keeps the colored success
/// sentence. A positive count is the uncolored unknown-key notice.
pub(crate) fn format_signature_completion_line(unknown_key: usize) -> String {
    if unknown_key == 0 {
        format_signature_success_line_colored()
    } else {
        "VALID (unknown key). Crypto-valid signatures are not a trusted pin.".to_string()
    }
}

/// Exit codes for signature / chain verification (0072 frozen table).
///
/// CLI wiring: `request_exit` + `take_requested_exit_code` so `main` can exit
/// with the distinct code without a full `ExitCode` refactor of every path.
/// Pure `decide_signature_exit` and the numeric consts live in
/// `crate::verify::signatures::sig_exit`.
pub mod sig_exit {
    pub use crate::verify::signatures::sig_exit::{
        INVALID_OR_CHAIN, OK, POLICY, UNSIGNED, decide_signature_exit,
    };

    /// Record a non-zero exit code for the CLI process (first-write-wins).
    pub fn request_exit(code: i32) {
        crate::output::requested_exit::request_exit(code);
    }

    /// Take the requested exit code (if any) and reset. Used by `main`.
    pub fn take_requested_exit_code() -> Option<i32> {
        crate::output::requested_exit::take_requested_exit_code()
    }
}

/// What a damaged synced entry does to the command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SyncedDamage {
    /// `verify --signatures`: it is an invalid entry, exit 1.
    Fails,
    /// `ledger status --verify-signatures`, which the Git hooks run: it is named
    /// and the command goes on. This machine cannot repair it, so a failure
    /// would stop every commit and push.
    Reported,
}

/// The check of `ledger status --verify-signatures`.
pub fn verify_ledger_signatures(layout: &Layout) -> Result<()> {
    let mut storage = StorageManager::init_with_layout(layout)?;
    let config = crate::config::load::load_config(layout).unwrap_or_default();
    let entries = crate::ledger::db::LedgerDb::new(storage.get_connection_mut())
        .get_all_committed_ledger_entries()
        .map_err(|e| miette::miette!("Failed to read ledger entries: {}", e))?;
    report_signatures(
        &entries,
        config.intent.require_signing,
        &config.intent.trusted_public_keys,
        config.intent.min_sig_version,
        SyncedDamage::Reported,
    )
}

pub fn verify_ledger_signatures_with_options(
    layout: &Layout,
    verify_signatures: bool,
    verify_chain: bool,
    strict_signatures: bool,
    against_export: Option<&Path>,
    exact: bool,
    json: bool,
) -> Result<()> {
    verify_ledger_signatures_with_options_and_adoption(
        layout,
        verify_signatures,
        verify_chain,
        strict_signatures,
        against_export,
        exact,
        json,
        false,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn verify_ledger_signatures_with_options_and_adoption(
    layout: &Layout,
    verify_signatures: bool,
    verify_chain: bool,
    strict_signatures: bool,
    against_export: Option<&Path>,
    exact: bool,
    json: bool,
    accept_adoption: bool,
) -> Result<()> {
    let mut storage = StorageManager::init_with_layout(layout)?;
    let config = crate::config::load::load_config(layout).unwrap_or_default();
    let signing_required = config.intent.require_signing || strict_signatures;
    let trusted_keys = &config.intent.trusted_public_keys;
    let min_sig_version = config.intent.min_sig_version;

    let (entries, head) = {
        let db = crate::ledger::db::LedgerDb::new(storage.get_connection_mut());
        let entries = db
            .get_all_committed_ledger_entries()
            .map_err(|e| miette::miette!("Failed to read ledger entries: {}", e))?;
        let head = db
            .get_chain_head()
            .map_err(|e| miette::miette!("Failed to read chain head: {}", e))?;
        (entries, head)
    };

    if json {
        return emit_verify_signatures_json(
            &entries,
            head.as_ref(),
            verify_signatures,
            verify_chain,
            against_export,
            exact,
            signing_required,
            trusted_keys,
            min_sig_version,
            strict_signatures,
            accept_adoption,
            if accept_adoption {
                Some(storage.get_connection())
            } else {
                None
            },
        );
    }

    if verify_chain || against_export.is_some() {
        if entries.is_empty() && against_export.is_none() {
            if head.is_some() {
                return Err(miette::miette!(
                    "Chain head exists but no ledger entries found (entries may have been wiped)."
                ));
            }
            eprintln!("Ledger is empty. No chain to verify.");
            return Ok(());
        }
        // 0841: the chain walk reads local entries only. The signatures of the
        // other entries are checked here, as `--json` does.
        let mut foreign = ForeignTally::default();
        if verify_signatures {
            for entry in entries.iter().filter(|e| e.origin != "LOCAL") {
                check_and_report_foreign(entry, &mut foreign);
            }
            if foreign.damaged > 0 {
                // First write wins: a damaged entry gives exit 1, as in `--json`.
                sig_exit::request_exit(sig_exit::INVALID_OR_CHAIN);
            }
        }
        verify_chain_integrity(
            &entries,
            head.as_ref(),
            against_export,
            exact,
            verify_signatures,
            signing_required,
            trusted_keys,
            min_sig_version,
            accept_adoption,
            if accept_adoption {
                Some(storage.get_connection())
            } else {
                None
            },
        )?;
        if let Some(line) = foreign.not_checked_line() {
            tracing::info!(target: "cli_summary", "{}", line);
        }
        if foreign.damaged > 0 {
            return Err(miette::miette!(
                "Ledger signature verification failed: {} entries have invalid or missing signatures.",
                foreign.damaged
            ));
        }
        return Ok(());
    }

    report_signatures(
        &entries,
        signing_required,
        trusted_keys,
        min_sig_version,
        SyncedDamage::Fails,
    )
}

/// The signature check without the chain, as text.
fn report_signatures(
    entries: &[crate::ledger::types::LedgerEntry],
    signing_required: bool,
    trusted_keys: &[String],
    min_sig_version: u32,
    synced_damage: SyncedDamage,
) -> Result<()> {
    if entries.is_empty() {
        eprintln!("Ledger is empty. No signatures to verify.");
        return Ok(());
    }

    tracing::info!(
        target: "cli_summary",
        "Verifying signatures for {} ledger entries (require_signing={}, min_sig_version={})...",
        entries.len(),
        signing_required,
        min_sig_version
    );
    let invalid = enumerate_invalid_ledger_entries_with_policy(
        entries,
        signing_required,
        trusted_keys,
        min_sig_version,
    );

    let invalid_tx_ids: std::collections::HashSet<&str> =
        invalid.iter().map(|(tx_id, _, _)| tx_id.as_str()).collect();
    let mut classes: Vec<SigEntryClass> = Vec::with_capacity(entries.len());
    let mut unknown_key = 0usize;
    let mut foreign = ForeignTally::default();

    for entry in entries {
        if entry.origin != "LOCAL" {
            classes.push(check_and_report_foreign(entry, &mut foreign));
            continue;
        }
        let status =
            crate::ledger::crypto::classify_entry_signature(entry, trusted_keys, min_sig_version);
        if matches!(
            status,
            crate::ledger::crypto::SignatureTrustStatus::ValidUnknownKey
        ) {
            unknown_key += 1;
        }
        let policy_invalid = invalid_tx_ids.contains(entry.tx_id.as_str());
        let class = class_for_sig_entry(true, status, signing_required, policy_invalid);
        classes.push(class);

        let short = if entry.tx_id.len() >= 8 {
            &entry.tx_id[..8]
        } else {
            &entry.tx_id
        };

        // Production emit routes through `sig_entry_stream` (N1 / DoD-5).
        // Policy-invalid crypto-valid rows force raw stderr like hard INVALID.
        let stream = if policy_invalid
            && matches!(
                status,
                crate::ledger::crypto::SignatureTrustStatus::ValidTrusted
                    | crate::ledger::crypto::SignatureTrustStatus::ValidUnknownKey
            ) {
            SigEntryStream::RawStderr
        } else {
            sig_entry_stream(status, signing_required)
        };

        match (status, stream) {
            (
                crate::ledger::crypto::SignatureTrustStatus::ValidTrusted
                | crate::ledger::crypto::SignatureTrustStatus::ValidUnknownKey,
                SigEntryStream::RawStderr,
            ) => {
                eprintln!(
                    "  [{}] TX {} signature verification FAILED!",
                    "INVALID".if_supports_color(Stream::Stderr, |s| s.red()),
                    short
                );
            }
            (
                crate::ledger::crypto::SignatureTrustStatus::ValidTrusted,
                SigEntryStream::CliSummaryDebug,
            ) => {
                // Per-entry detail at debug! — visible under --verbose (DEBUG
                // layer); hidden at product default INFO and under --quiet /
                // machine (0100 / 0093 DoD-5).
                tracing::debug!(
                    target: "cli_summary",
                    "  [{}] TX {}",
                    status.as_str().if_supports_color(Stream::Stdout, |s| s.green()),
                    short
                );
            }
            (
                crate::ledger::crypto::SignatureTrustStatus::ValidUnknownKey,
                SigEntryStream::CliSummaryDebug,
            ) => {
                // Amber/yellow: crypto-valid but unpinned key is not full
                // success — shared vocabulary with doctor [sig-pin] warning
                // ("unknown key", "pin", "trusted").
                tracing::debug!(
                    target: "cli_summary",
                    "  [{}] TX {}",
                    status.as_str().if_supports_color(Stream::Stdout, |s| s.yellow()),
                    short
                );
            }
            (crate::ledger::crypto::SignatureTrustStatus::Invalid, _) => {
                eprintln!(
                    "  [{}] TX {} signature verification FAILED!",
                    "INVALID".if_supports_color(Stream::Stderr, |s| s.red()),
                    short
                );
            }
            (crate::ledger::crypto::SignatureTrustStatus::Unsigned, SigEntryStream::RawStderr) => {
                eprintln!(
                    "  [{}] TX {} has no signature — treating as verification failure.",
                    "UNSIGNED".if_supports_color(Stream::Stderr, |s| s.yellow()),
                    short
                );
            }
            (
                crate::ledger::crypto::SignatureTrustStatus::Unsigned,
                SigEntryStream::CliSummaryDebug,
            ) => {
                tracing::debug!(
                    target: "cli_summary",
                    "  [{}] TX {} has no signature (signing not required, skipping).",
                    "SKIP".if_supports_color(Stream::Stdout, |s| s.yellow()),
                    short
                );
            }
        }
    }

    // Aggregate tallies are pure over `classes` — independent of quiet/default
    // filters (DoD-6). Same fixture always yields the same counts.
    // The summary counts every damaged entry. Whether a synced one fails the
    // command depends on who asks.
    let aggregates = tally_signature_classes(classes, invalid.len() + foreign.damaged);
    let failing = match synced_damage {
        SyncedDamage::Fails => aggregates.invalid,
        SyncedDamage::Reported => invalid.len(),
    };

    if aggregates.federated_skip > 0 {
        tracing::debug!(
            target: "cli_summary",
            "  [{}]: {}",
            "SKIP (federated)".if_supports_color(Stream::Stdout, |s| s.yellow()),
            aggregates.federated_skip
        );
    }

    tracing::info!(
        target: "cli_summary",
        "{}",
        format_summary_line_colored(&aggregates)
    );

    if failing == 0 && foreign.damaged > 0 {
        if let Some(line) = foreign.not_checked_line() {
            tracing::info!(target: "cli_summary", "{}", line);
        }
        if unknown_key > 0 {
            tracing::info!(
                target: "cli_summary",
                "{}",
                format_signature_completion_line(unknown_key)
            );
        }
        let damaged = if foreign.damaged == 1 {
            "synced entry is"
        } else {
            "synced entries are"
        };
        tracing::info!(
            target: "cli_summary",
            "{} {damaged} damaged. This does not stop the command; run `ledgerful verify --signatures` for the full check.",
            foreign.damaged
        );
        Ok(())
    } else if failing == 0 {
        match foreign.not_checked_line() {
            None => tracing::info!(
                target: "cli_summary",
                "{}",
                format_signature_completion_line(unknown_key)
            ),
            Some(line) => {
                if unknown_key > 0 {
                    tracing::info!(
                        target: "cli_summary",
                        "{}",
                        format_signature_completion_line(unknown_key)
                    );
                }
                tracing::info!(
                    target: "cli_summary",
                    "{} No invalid signature was found.",
                    line
                );
            }
        }
        Ok(())
    } else {
        let code = sig_exit::decide_signature_exit(failing, aggregates.unsigned_fail, false);
        sig_exit::request_exit(code);
        if code == sig_exit::UNSIGNED {
            Err(miette::miette!(
                "Ledger signature verification failed: {} unsigned entries (exit {}).",
                aggregates.unsigned_fail,
                sig_exit::UNSIGNED
            ))
        } else {
            Err(miette::miette!(
                "Ledger signature verification failed: {} entries have invalid or missing signatures.",
                failing
            ))
        }
    }
}

fn compute_entry_hash_for_verify(entry: &crate::ledger::types::LedgerEntry) -> Result<String> {
    crate::ledger::crypto::compute_entry_hash_for_entry(entry)
        .map_err(|e| miette::miette!("Failed to compute entry hash for TX {}: {e}", entry.tx_id))
}

#[allow(clippy::too_many_arguments)]
fn verify_chain_integrity(
    entries: &[crate::ledger::types::LedgerEntry],
    head: Option<&crate::ledger::types::ChainHead>,
    against_export: Option<&Path>,
    exact: bool,
    verify_signatures: bool,
    signing_required: bool,
    trusted_keys: &[String],
    min_sig_version: u32,
    accept_adoption: bool,
    adoption_conn: Option<&rusqlite::Connection>,
) -> Result<()> {
    // Distinguish a real stored chain head from one we will synthesize for
    // pre-chain/legacy ledgers. The integrity check that binds the computed
    // chain to the stored head must only run for real heads; a synthesized
    // head IS the computed chain, so comparing it to itself is meaningless.
    let head_is_real = head.is_some();
    let local_head = head.cloned();

    let mut chain_break: Option<String> = None;
    let mut prev_hash: Option<String> = None;
    let mut chain_length: i64 = 0;

    // Shared chain iterator (RT-C4): walk by prev_hash linkage; exclude federated.
    let walk = crate::ledger::chain_iter::iter_local_chain_with_head(entries, head);
    if walk.federated_skipped > 0 {
        tracing::info!(
            target: "cli_summary",
            "  [{}]: {}",
            "SKIP (federated)".if_supports_color(Stream::Stdout, |s| s.yellow()),
            walk.federated_skipped
        );
    }
    if !walk.forks.is_empty() {
        sig_exit::request_exit(sig_exit::INVALID_OR_CHAIN);
        return Err(miette::miette!(
            "CHAIN_BREAK: detected {} fork(s) in local chain (first parent hash {}).",
            walk.forks.len(),
            walk.forks[0].0
        ));
    }
    // The chain link check operates on the LOCAL walk when there is a real
    // stored head OR when entries already contain prev_hash links.  A real
    // stored head's genesis is the timestamp of the first in-chain entry.  If
    // there is no stored head and no entries have prev_hash, the ledger is
    // pre-chain/benign: verify standalone signatures if requested, but do not
    // walk a non-existent chain. The export comparison below uses a synthesized
    // head for that case.
    let has_any_prev_link = walk.ordered.iter().any(|e| e.prev_hash.is_some())
        || entries
            .iter()
            .any(|e| e.origin == "LOCAL" && e.prev_hash.is_some());
    let should_walk_chain = head_is_real || has_any_prev_link;

    // Extra genesis and orphans are reported after the signed-chain walk, the
    // head check, and against-export classification. Returning here used to
    // hide chain length and make `--against-export` diverge on a 1-entry walk.
    let chain_entries: &[crate::ledger::types::LedgerEntry] = if should_walk_chain {
        &walk.ordered
    } else {
        // Pre-chain: verify LOCAL entries only, in stable order.
        &walk.ordered
    };

    // What the signature line counts: the entries whose signature was checked.
    let mut classes: Vec<SigEntryClass> = Vec::new();
    let mut unknown_key = 0usize;
    for entry in chain_entries {
        if verify_signatures {
            let status = crate::ledger::crypto::classify_entry_signature(
                entry,
                trusted_keys,
                min_sig_version,
            );
            match status {
                crate::ledger::crypto::SignatureTrustStatus::Invalid => {
                    sig_exit::request_exit(sig_exit::INVALID_OR_CHAIN);
                    return Err(miette::miette!(
                        "Signature verification failed for TX {} (chain break).",
                        entry.tx_id
                    ));
                }
                crate::ledger::crypto::SignatureTrustStatus::Unsigned if signing_required => {
                    sig_exit::request_exit(sig_exit::UNSIGNED);
                    return Err(miette::miette!(
                        "TX {} is missing a signature (chain-required-after-genesis; exit {}).",
                        entry.tx_id,
                        sig_exit::UNSIGNED
                    ));
                }
                crate::ledger::crypto::SignatureTrustStatus::ValidTrusted
                | crate::ledger::crypto::SignatureTrustStatus::ValidUnknownKey
                | crate::ledger::crypto::SignatureTrustStatus::Unsigned => {}
            }
            unknown_key += usize::from(matches!(
                status,
                crate::ledger::crypto::SignatureTrustStatus::ValidUnknownKey
            ));
            classes.push(class_for_sig_entry(true, status, signing_required, false));
        }

        if !should_walk_chain {
            continue;
        }

        if let Some(expected_prev) = prev_hash.as_ref() {
            match &entry.prev_hash {
                Some(actual_prev) if actual_prev == expected_prev => {}
                other => {
                    let detail = match other {
                        Some(actual) => {
                            format!("expected prev_hash {}, found {}", expected_prev, actual)
                        }
                        None => {
                            format!("expected prev_hash {} but entry has none", expected_prev)
                        }
                    };
                    chain_break = Some(format!("Chain break at TX {}: {}", entry.tx_id, detail));
                    break;
                }
            }
        } else if entry.prev_hash.is_some() {
            chain_break = Some(format!(
                "Chain break at TX {}: genesis entry must have no prev_hash",
                entry.tx_id
            ));
            break;
        }
        chain_length += 1;
        prev_hash = Some(compute_entry_hash_for_verify(entry)?);
    }

    let extra_n = if should_walk_chain {
        walk.extra_genesis.len()
    } else {
        0
    };
    let summary = match local_head.as_ref() {
        Some(head_ref) => {
            let agree = prev_hash.as_deref() == Some(head_ref.latest_entry_hash.as_str())
                && chain_length == head_ref.length;
            let word = if agree { "agree" } else { "differ" };
            format!(
                "Signed chain length {chain_length} vs head length {} ({word}); {extra_n} extra genesis row(s) outside that chain.",
                head_ref.length
            )
        }
        None => format!(
            "Signed chain length {chain_length} vs head length none (no stored head); {extra_n} extra genesis row(s) outside that chain."
        ),
    };

    if let Some(msg) = chain_break {
        sig_exit::request_exit(sig_exit::INVALID_OR_CHAIN);
        return Err(miette::miette!("{summary} {msg}"));
    }

    // Fail-closed: if the chain head has been stripped from a DB that contains
    // in-chain entries (entries with prev_hash set), treat it as a downgrade. If
    // no entry has ever referenced chain state, the ledger is pre-chain/benign.
    // Against-export still runs below for a pre-chain ledger that has an export.
    if !head_is_real && !entries.is_empty() && against_export.is_none() {
        let any_prev = entries.iter().any(|e| e.prev_hash.is_some());
        if any_prev {
            return Err(miette::miette!(
                "{summary} Chain head is missing but ledger entries have prev_hash values; downgrade detected."
            ));
        }
        report_chain_signatures(entries, verify_signatures, classes, unknown_key);
        tracing::info!(
            target: "cli_summary",
            "Chain not yet started (pre-chain ledger). No chain to verify."
        );
        return Ok(());
    }

    if let Some(head_ref) = local_head.as_ref() {
        let expected_latest = prev_hash.as_deref().unwrap_or("");
        if expected_latest != head_ref.latest_entry_hash {
            return Err(miette::miette!(
                "{summary} Chain head mismatch: computed latest entry hash {} does not match stored head {}",
                expected_latest,
                head_ref.latest_entry_hash
            ));
        }
        if chain_length != head_ref.length {
            return Err(miette::miette!(
                "{summary} Chain length mismatch: computed {} linked entries but head claims {}",
                chain_length,
                head_ref.length
            ));
        }
        let head_sig = head_ref.head_signature.as_deref().unwrap_or("");
        let head_pub = head_ref.head_public_key.as_deref().unwrap_or("");
        if !crate::ledger::crypto::verify_chain_head(
            &head_ref.latest_entry_hash,
            &head_ref.genesis,
            head_ref.length,
            head_sig,
            head_pub,
        ) {
            return Err(miette::miette!(
                "{summary} Chain head signature verification failed for head {}.",
                head_ref.latest_entry_hash
            ));
        }
    }

    // When an export is supplied we must compare against it even if the local
    // chain head is missing or the ledger is pre-chain. A passing checkpoint
    // does not clear extra genesis.
    #[cfg_attr(not(feature = "export"), allow(unused_mut))]
    let mut compared: Option<String> = None;
    if let Some(export_path) = against_export {
        #[cfg(feature = "export")]
        {
            match compare_against_export_path(
                entries,
                local_head.as_ref(),
                head_is_real,
                prev_hash.as_deref(),
                chain_length,
                export_path,
                exact,
            ) {
                Ok(line) => compared = Some(line),
                Err(err) => return Err(miette::miette!("{summary} {err}")),
            }
        }
        #[cfg(not(feature = "export"))]
        {
            let _ = (export_path, exact, chain_length, head_is_real);
            return Err(miette::miette!(
                "{summary} verify --against-export requires the export feature; rebuild with --features export"
            ));
        }
    }
    // `--exact` is only meaningful with `--against-export` (CLI rejects otherwise).
    let _ = exact;

    if should_walk_chain && !walk.extra_genesis.is_empty() {
        if accept_adoption {
            let decision = match adoption_conn {
                Some(conn) => crate::commands::ledger_adopt::decide_adoption(
                    conn,
                    entries,
                    local_head.as_ref(),
                ),
                None => crate::commands::ledger_adopt::AdoptionDecision {
                    accepted: false,
                    adopted_count: 0,
                    unresolved_count: walk.extra_genesis.len(),
                    manifest_digest: String::new(),
                    message: "no adoption manifest is stored".to_string(),
                },
            };
            if decision.accepted {
                tracing::info!(
                    target: "cli_summary",
                    "{summary} historical continuity not established. adopted={} unresolved={}",
                    decision.adopted_count,
                    decision.unresolved_count
                );
            } else {
                sig_exit::request_exit(sig_exit::INVALID_OR_CHAIN);
                return Err(miette::miette!(
                    "{summary} historical continuity not established. {}",
                    decision.message
                ));
            }
        } else {
            sig_exit::request_exit(sig_exit::INVALID_OR_CHAIN);
            return Err(miette::miette!(
                "{summary} Chain break: {} additional genesis entr(y/ies) with null prev_hash after chain started (first: {}).",
                walk.extra_genesis.len(),
                walk.extra_genesis[0].tx_id
            ));
        }
    }
    if should_walk_chain && !walk.orphans.is_empty() {
        sig_exit::request_exit(sig_exit::INVALID_OR_CHAIN);
        return Err(miette::miette!(
            "{summary} Chain break: {} orphan LOCAL entr(y/ies) not linked by prev_hash (first: {}).",
            walk.orphans.len(),
            walk.orphans[0].tx_id
        ));
    }

    report_chain_signatures(entries, verify_signatures, classes, unknown_key);
    if let Some(head_ref) = local_head.as_ref() {
        tracing::info!(
            target: "cli_summary",
            "Chain verified: {} linked entries from genesis {} to head {}.",
            head_ref.length,
            head_ref.genesis,
            head_ref.latest_entry_hash
        );
    }
    if let Some(line) = compared {
        tracing::info!(target: "cli_summary", "{}", line);
    }

    Ok(())
}

/// The signature count of a run with the chain: the chain entries that were
/// checked, and the entries of other origins.
fn report_chain_signatures(
    entries: &[crate::ledger::types::LedgerEntry],
    verify_signatures: bool,
    mut classes: Vec<SigEntryClass>,
    unknown_key: usize,
) {
    if !verify_signatures {
        return;
    }
    let mut damaged = 0;
    for entry in entries.iter().filter(|e| e.origin != "LOCAL") {
        classes.push(match check_foreign_entry(entry) {
            ForeignCheck::Verified => SigEntryClass::Valid,
            ForeignCheck::Damaged => {
                damaged += 1;
                SigEntryClass::Invalid
            }
            ForeignCheck::Unsigned
            | ForeignCheck::AuthorNotKept
            | ForeignCheck::LinkedProject
            | ForeignCheck::OtherOrigin => SigEntryClass::Federated,
        });
    }
    let aggregates = tally_signature_classes(classes, damaged);
    tracing::info!(
        target: "cli_summary",
        "{}",
        format_summary_line_colored(&aggregates)
    );
    if unknown_key > 0 {
        tracing::info!(
            target: "cli_summary",
            "{}",
            format_signature_completion_line(unknown_key)
        );
    }
}

/// Against-export comparison (checkpoint default or exact). Gated on `export`
/// so `--no-default-features` builds do not pull zip/export solely via verify.
#[cfg(feature = "export")]
fn compare_against_export_path(
    entries: &[crate::ledger::types::LedgerEntry],
    local_head: Option<&crate::ledger::types::ChainHead>,
    head_is_real: bool,
    computed_latest_hash: Option<&str>,
    chain_length: i64,
    export_path: &Path,
    exact: bool,
) -> Result<String> {
    use crate::ledger::chain_checkpoint::{
        CheckpointMode, compare_against_export, load_checkpoint_head, ordered_local_for_head,
        ordered_local_for_head_with_head,
    };

    let export_head = load_checkpoint_head(export_path)?;

    // An empty local ledger compared to a non-empty export is itself a
    // rollback/wipe signal: every local entry was deleted. This takes
    // precedence over the "No local chain head" error, because with no
    // local entries there is simply nothing to compare except the wipe.
    if entries.is_empty() {
        return Err(miette::miette!(
            "Local ledger is empty but export shows {} linked entries (rollback/wipe detected).",
            export_head.length
        ));
    }

    // Synthesize a local head for pre-chain/legacy ledgers so they can be
    // checked against an exported checkpoint. Use the same helper the export
    // path uses so the synthesized head matches exactly.
    let local_head = if let Some(h) = local_head {
        h.clone()
    } else {
        // Fail-closed downgrade mitigation: if entries already have
        // prev_hash links but the chain_head row is missing, the signed
        // head has been stripped (Option-A downgrade). Do not let
        // --against-export synthesize a head that would pass.
        let any_prev = entries.iter().any(|e| e.prev_hash.is_some());
        if any_prev {
            return Err(miette::miette!(
                "Chain head is missing but entries have chain links (downgrade detected)"
            ));
        }
        crate::export::soc2::synthesize_chain_head(entries).ok_or_else(|| {
            miette::miette!("No local chain head and no entries to compare against export")
        })?
    };

    // Bind the live chain to the stored local head before comparing against
    // the export. This catches local truncation or insertion attacks that leave
    // chain_head untouched. Skip this when the local head was synthesized
    // from the same entries we just walked, because in that case it is
    // guaranteed to match and the export comparison is the real validation.
    if head_is_real {
        let computed = computed_latest_hash.unwrap_or("");
        if computed != local_head.latest_entry_hash {
            return Err(miette::miette!(
                "Chain head mismatch: computed latest entry hash {} does not match stored head {} (local chain altered).",
                computed,
                local_head.latest_entry_hash
            ));
        }
        if chain_length != local_head.length {
            return Err(miette::miette!(
                "Chain length mismatch: computed {} linked entries but head claims {} (local truncation/insertion detected).",
                chain_length,
                local_head.length
            ));
        }
        let head_sig = local_head.head_signature.as_deref().unwrap_or("");
        let head_pub = local_head.head_public_key.as_deref().unwrap_or("");
        if !crate::ledger::crypto::verify_chain_head(
            &local_head.latest_entry_hash,
            &local_head.genesis,
            local_head.length,
            head_sig,
            head_pub,
        ) {
            return Err(miette::miette!(
                "Chain head signature verification failed for head {}.",
                local_head.latest_entry_hash
            ));
        }
    }

    let ordered = if head_is_real {
        ordered_local_for_head_with_head(entries, Some(&local_head))
    } else {
        ordered_local_for_head(entries)
    };
    let mode = if exact {
        CheckpointMode::Exact
    } else {
        CheckpointMode::Checkpoint
    };
    compare_against_export(&ordered, &local_head, &export_head, mode)?;
    let relation = if exact {
        "the live chain has the same head".to_string()
    } else {
        format!(
            "the live chain holds its head, with {} entries after it",
            local_head.length - export_head.length
        )
    };
    Ok(format!(
        "Compared with export {}: {} linked entries to head {}; {relation}.",
        export_path.display(),
        export_head.length,
        export_head.latest_entry_hash
    ))
}

#[allow(clippy::too_many_arguments)]
fn build_verify_signatures_json(
    entries: &[crate::ledger::types::LedgerEntry],
    head: Option<&crate::ledger::types::ChainHead>,
    verify_signatures: bool,
    verify_chain: bool,
    against_export: Option<&Path>,
    exact: bool,
    signing_required: bool,
    trusted_keys: &[String],
    min_sig_version: u32,
    strict_signatures: bool,
) -> Result<(VerifySignaturesJson, Option<String>)> {
    let chain_requested = verify_chain || against_export.is_some();
    let signatures = if verify_signatures {
        tally_signatures_dimension(entries, signing_required, trusted_keys, min_sig_version)
    } else {
        VerifySignaturesDimensionJson::unchecked()
    };

    let (chain, checkpoint, first_human, chain_break) = if chain_requested {
        collect_chain_and_checkpoint_for_json(
            entries,
            head,
            against_export,
            exact,
            verify_signatures,
            signing_required,
            trusted_keys,
            min_sig_version,
        )?
    } else {
        (VerifyChainDimensionJson::unchecked(), None, None, false)
    };

    let unsigned_fail = signatures.unsigned;
    let invalid = signatures.invalid;
    let exit = sig_exit::decide_signature_exit(invalid, unsigned_fail, chain_break);
    let ok = exit == sig_exit::OK && checkpoint.as_ref().is_none_or(|c| c.result.is_pass());
    let exit_code = if ok {
        sig_exit::OK
    } else if exit != sig_exit::OK {
        exit
    } else {
        sig_exit::INVALID_OR_CHAIN
    };

    let mut payload = VerifySignaturesJson {
        schema_version: diagnostic_schema_version(),
        kind: verify_signatures_kind(),
        ok,
        exit_code,
        strict: strict_signatures,
        signatures,
        chain,
        checkpoint,
        adoption: None,
        assurance: super::diagnostic::VerifyAssuranceJson::default(),
    };
    payload.assurance = signature_assurance(&payload);
    Ok((payload, first_human))
}

#[allow(clippy::too_many_arguments)]
fn emit_verify_signatures_json(
    entries: &[crate::ledger::types::LedgerEntry],
    head: Option<&crate::ledger::types::ChainHead>,
    verify_signatures: bool,
    verify_chain: bool,
    against_export: Option<&Path>,
    exact: bool,
    signing_required: bool,
    trusted_keys: &[String],
    min_sig_version: u32,
    strict_signatures: bool,
    accept_adoption: bool,
    adoption_conn: Option<&rusqlite::Connection>,
) -> Result<()> {
    let (mut payload, first_human) = build_verify_signatures_json(
        entries,
        head,
        verify_signatures,
        verify_chain,
        against_export,
        exact,
        signing_required,
        trusted_keys,
        min_sig_version,
        strict_signatures,
    )?;
    if accept_adoption {
        let decision = match adoption_conn {
            Some(conn) => crate::commands::ledger_adopt::decide_adoption(conn, entries, head),
            None => crate::commands::ledger_adopt::AdoptionDecision {
                accepted: false,
                adopted_count: 0,
                unresolved_count: payload.chain.extra_genesis_count,
                manifest_digest: String::new(),
                message: "no adoption manifest is stored".to_string(),
            },
        };
        if decision.accepted {
            payload
                .chain
                .breaks
                .retain(|item| item.kind != ChainBreakKind::ExtraGenesis);
            payload.chain.break_count = payload.chain.breaks.len().saturating_add(
                if payload
                    .chain
                    .head
                    .as_ref()
                    .is_some_and(|h| !h.signature_valid || !h.hash_match || !h.length_match)
                {
                    1
                } else {
                    0
                },
            );
            let checkpoint_fail = payload
                .checkpoint
                .as_ref()
                .is_some_and(|item| !item.result.is_pass());
            if payload.signatures.invalid == 0 && payload.chain.break_count == 0 && !checkpoint_fail
            {
                payload.ok = true;
                payload.exit_code = sig_exit::OK;
            }
        }
        payload.adoption = Some(crate::commands::verify::diagnostic::VerifyAdoptionJson {
            accepted: decision.accepted,
            adopted_count: decision.adopted_count,
            unresolved_count: decision.unresolved_count,
            historical_continuity: "notEstablished".to_string(),
            manifest_digest: decision.manifest_digest,
        });
    }
    payload.assurance = signature_assurance(&payload);
    let ok = payload.ok;
    let exit_code = payload.exit_code;
    let unsigned_fail = payload.signatures.unsigned;
    let invalid = payload.signatures.invalid;
    println!("{}", payload.to_json_string()?);

    if ok {
        Ok(())
    } else {
        sig_exit::request_exit(exit_code);
        if let Some(msg) = first_human {
            Err(miette::miette!("{}", msg))
        } else if exit_code == sig_exit::UNSIGNED {
            Err(miette::miette!(
                "Ledger signature verification failed: {} unsigned entries (exit {}).",
                unsigned_fail,
                sig_exit::UNSIGNED
            ))
        } else {
            Err(miette::miette!(
                "Ledger signature verification failed: {} entries have invalid or missing signatures.",
                invalid
            ))
        }
    }
}

fn tally_signatures_dimension(
    entries: &[crate::ledger::types::LedgerEntry],
    signing_required: bool,
    trusted_keys: &[String],
    min_sig_version: u32,
) -> VerifySignaturesDimensionJson {
    let invalid = enumerate_invalid_ledger_entries_with_policy(
        entries,
        signing_required,
        trusted_keys,
        min_sig_version,
    );
    let invalid_tx_ids: std::collections::HashSet<&str> =
        invalid.iter().map(|(tx_id, _, _)| tx_id.as_str()).collect();
    let mut classes: Vec<SigEntryClass> = Vec::with_capacity(entries.len());
    let mut trusted = 0usize;
    let mut unknown_key = 0usize;
    let mut sample_ids: Vec<String> = Vec::new();
    let mut foreign = ForeignTally::default();
    let mut damaged_samples: Vec<(String, Option<String>)> = Vec::new();

    for entry in entries {
        if entry.origin != "LOCAL" {
            let check = check_foreign_entry(entry);
            foreign.add(check);
            classes.push(match check {
                ForeignCheck::Verified => SigEntryClass::Valid,
                ForeignCheck::Damaged => {
                    sample_ids.push(entry.tx_id.clone());
                    damaged_samples.push((entry.tx_id.clone(), entry.trace_id.clone()));
                    SigEntryClass::Invalid
                }
                ForeignCheck::Unsigned
                | ForeignCheck::AuthorNotKept
                | ForeignCheck::LinkedProject
                | ForeignCheck::OtherOrigin => SigEntryClass::Federated,
            });
            continue;
        }
        let status =
            crate::ledger::crypto::classify_entry_signature(entry, trusted_keys, min_sig_version);
        match status {
            crate::ledger::crypto::SignatureTrustStatus::ValidTrusted => trusted += 1,
            crate::ledger::crypto::SignatureTrustStatus::ValidUnknownKey => unknown_key += 1,
            crate::ledger::crypto::SignatureTrustStatus::Invalid
            | crate::ledger::crypto::SignatureTrustStatus::Unsigned => {}
        }
        let policy_invalid = invalid_tx_ids.contains(entry.tx_id.as_str());
        let class = class_for_sig_entry(true, status, signing_required, policy_invalid);
        if matches!(
            class,
            SigEntryClass::Invalid | SigEntryClass::UnsignedRequired
        ) {
            sample_ids.push(entry.tx_id.clone());
        }
        classes.push(class);
    }

    let other_origins =
        entries
            .iter()
            .any(|e| e.origin != "LOCAL")
            .then(|| VerifyOtherOriginsJson {
                verified: foreign.verified,
                damaged: foreign.damaged,
                not_checked: VerifyNotCheckedJson {
                    unsigned: foreign.unsigned,
                    author_not_kept: foreign.author_not_kept,
                    linked_project: foreign.linked_project,
                    other_origin: foreign.other_origin,
                },
                damaged_samples: cap_sorted_damaged_samples(damaged_samples),
            });
    let aggregates = tally_signature_classes(classes, invalid.len() + foreign.damaged);
    VerifySignaturesDimensionJson {
        checked: true,
        valid: aggregates.valid,
        invalid: aggregates.invalid,
        unsigned: aggregates.unsigned_fail,
        skipped: aggregates.skipped,
        federated_skip: aggregates.federated_skip,
        trust: VerifySignatureTrustJson {
            trusted,
            unknown_key,
            pin_empty: trusted_keys.is_empty(),
        },
        invalid_samples: cap_sorted_invalid_samples(sample_ids),
        other_origins,
    }
}

fn chain_head_dimension(
    head: &crate::ledger::types::ChainHead,
    computed_latest: Option<&str>,
    computed_length: i64,
    compare_computed: bool,
) -> VerifyChainHeadJson {
    let head_sig = head.head_signature.as_deref().unwrap_or("");
    let head_pub = head.head_public_key.as_deref().unwrap_or("");
    let signature_valid = crate::ledger::crypto::verify_chain_head(
        &head.latest_entry_hash,
        &head.genesis,
        head.length,
        head_sig,
        head_pub,
    );
    let expected_latest = computed_latest.unwrap_or("");
    let (hash_match, length_match) = if compare_computed {
        (
            expected_latest == head.latest_entry_hash,
            computed_length == head.length,
        )
    } else {
        (true, true)
    };
    VerifyChainHeadJson {
        signature_valid,
        hash_match,
        length_match,
    }
}

#[allow(clippy::too_many_arguments)]
fn collect_chain_and_checkpoint_for_json(
    entries: &[crate::ledger::types::LedgerEntry],
    head: Option<&crate::ledger::types::ChainHead>,
    against_export: Option<&Path>,
    exact: bool,
    verify_signatures: bool,
    signing_required: bool,
    trusted_keys: &[String],
    min_sig_version: u32,
) -> Result<(
    VerifyChainDimensionJson,
    Option<VerifyCheckpointJson>,
    Option<String>,
    bool,
)> {
    if entries.is_empty() && against_export.is_none() {
        if let Some(head_ref) = head {
            return Ok((
                VerifyChainDimensionJson {
                    checked: true,
                    linked_entries: 0,
                    extra_genesis_count: 0,
                    break_count: 1,
                    breaks: vec![],
                    head: Some(chain_head_dimension(head_ref, None, 0, true)),
                },
                None,
                Some(
                    "Chain head exists but no ledger entries found (entries may have been wiped)."
                        .to_string(),
                ),
                true,
            ));
        }
        return Ok((
            VerifyChainDimensionJson {
                checked: true,
                ..VerifyChainDimensionJson::unchecked()
            },
            None,
            None,
            false,
        ));
    }

    let walk = crate::ledger::chain_iter::iter_local_chain_with_head(entries, head);
    let head_is_real = head.is_some();
    let has_any_prev_link = walk.ordered.iter().any(|e| e.prev_hash.is_some())
        || entries
            .iter()
            .any(|e| e.origin == "LOCAL" && e.prev_hash.is_some());
    let should_walk_chain = head_is_real || has_any_prev_link;

    let mut breaks: Vec<VerifyChainBreakJson> = Vec::new();
    let mut first_human: Option<String> = None;

    if !walk.forks.is_empty() {
        first_human.get_or_insert_with(|| {
            format!(
                "CHAIN_BREAK: detected {} fork(s) in local chain (first parent hash {}).",
                walk.forks.len(),
                walk.forks[0].0
            )
        });
        for (_parent, kids) in &walk.forks {
            for tx in kids {
                breaks.push(VerifyChainBreakJson {
                    tx_id: tx.clone(),
                    kind: ChainBreakKind::Fork,
                });
            }
        }
    }
    if should_walk_chain && !walk.extra_genesis.is_empty() {
        first_human.get_or_insert_with(|| {
            format!(
                "Chain break: {} additional genesis entr(y/ies) with null prev_hash after chain started (first: {}).",
                walk.extra_genesis.len(),
                walk.extra_genesis[0].tx_id
            )
        });
        for e in &walk.extra_genesis {
            breaks.push(VerifyChainBreakJson {
                tx_id: e.tx_id.clone(),
                kind: ChainBreakKind::ExtraGenesis,
            });
        }
    }
    if should_walk_chain && !walk.orphans.is_empty() {
        first_human.get_or_insert_with(|| {
            format!(
                "Chain break: {} orphan LOCAL entr(y/ies) not linked by prev_hash (first: {}).",
                walk.orphans.len(),
                walk.orphans[0].tx_id
            )
        });
        for e in &walk.orphans {
            breaks.push(VerifyChainBreakJson {
                tx_id: e.tx_id.clone(),
                kind: ChainBreakKind::Orphan,
            });
        }
    }

    let mut prev_hash: Option<String> = None;
    let mut chain_length: i64 = 0;
    if should_walk_chain {
        for entry in &walk.ordered {
            if verify_signatures {
                let status = crate::ledger::crypto::classify_entry_signature(
                    entry,
                    trusted_keys,
                    min_sig_version,
                );
                match status {
                    crate::ledger::crypto::SignatureTrustStatus::Invalid => {
                        first_human.get_or_insert_with(|| {
                            format!(
                                "Signature verification failed for TX {} (chain break).",
                                entry.tx_id
                            )
                        });
                    }
                    crate::ledger::crypto::SignatureTrustStatus::Unsigned if signing_required => {
                        first_human.get_or_insert_with(|| {
                            format!(
                                "TX {} is missing a signature (chain-required-after-genesis; exit {}).",
                                entry.tx_id,
                                sig_exit::UNSIGNED
                            )
                        });
                    }
                    _ => {}
                }
            }
            if let Some(expected_prev) = prev_hash.as_ref() {
                match &entry.prev_hash {
                    Some(actual_prev) if actual_prev == expected_prev => {}
                    Some(_) => {
                        first_human.get_or_insert_with(|| {
                            format!(
                                "Chain break at TX {}: expected prev_hash {}, found {}",
                                entry.tx_id,
                                expected_prev,
                                entry.prev_hash.as_deref().unwrap_or("")
                            )
                        });
                        breaks.push(VerifyChainBreakJson {
                            tx_id: entry.tx_id.clone(),
                            kind: ChainBreakKind::HashMismatch,
                        });
                    }
                    None => {
                        first_human.get_or_insert_with(|| {
                            format!(
                                "Chain break at TX {}: expected prev_hash {} but entry has none",
                                entry.tx_id, expected_prev
                            )
                        });
                        breaks.push(VerifyChainBreakJson {
                            tx_id: entry.tx_id.clone(),
                            kind: ChainBreakKind::MissingPrev,
                        });
                    }
                }
            } else if entry.prev_hash.is_some() {
                first_human.get_or_insert_with(|| {
                    format!(
                        "Chain break at TX {}: genesis entry must have no prev_hash",
                        entry.tx_id
                    )
                });
                breaks.push(VerifyChainBreakJson {
                    tx_id: entry.tx_id.clone(),
                    kind: ChainBreakKind::GenesisHasPrev,
                });
            }
            chain_length += 1;
            prev_hash = Some(compute_entry_hash_for_verify(entry)?);
        }
    }

    if !head_is_real && !entries.is_empty() {
        let any_prev = entries.iter().any(|e| e.prev_hash.is_some());
        if any_prev {
            first_human.get_or_insert_with(|| {
                "Chain head is missing but ledger entries have prev_hash values; downgrade detected."
                    .to_string()
            });
        }
    }

    if let Some(head_ref) = head {
        let expected_latest = prev_hash.as_deref().unwrap_or("");
        if should_walk_chain && expected_latest != head_ref.latest_entry_hash {
            first_human.get_or_insert_with(|| {
                format!(
                    "Chain head mismatch: computed latest entry hash {} does not match stored head {}",
                    expected_latest, head_ref.latest_entry_hash
                )
            });
        }
        if should_walk_chain && chain_length != head_ref.length {
            first_human.get_or_insert_with(|| {
                format!(
                    "Chain length mismatch: computed {} linked entries but head claims {}",
                    chain_length, head_ref.length
                )
            });
        }
        let head_sig = head_ref.head_signature.as_deref().unwrap_or("");
        let head_pub = head_ref.head_public_key.as_deref().unwrap_or("");
        if !crate::ledger::crypto::verify_chain_head(
            &head_ref.latest_entry_hash,
            &head_ref.genesis,
            head_ref.length,
            head_sig,
            head_pub,
        ) {
            first_human.get_or_insert_with(|| {
                format!(
                    "Chain head signature verification failed for head {}.",
                    head_ref.latest_entry_hash
                )
            });
        }
    }

    let extra_genesis_count = if should_walk_chain {
        walk.extra_genesis.len()
    } else {
        0
    };
    let break_count = breaks.len();
    let chain = VerifyChainDimensionJson {
        checked: true,
        linked_entries: chain_length,
        extra_genesis_count,
        break_count,
        breaks: cap_sorted_breaks(breaks),
        head: head.map(|head_ref| {
            chain_head_dimension(
                head_ref,
                prev_hash.as_deref(),
                chain_length,
                should_walk_chain,
            )
        }),
    };

    let checkpoint = if let Some(export_path) = against_export {
        Some(collect_checkpoint_for_json(
            entries,
            head,
            head_is_real,
            prev_hash.as_deref(),
            chain_length,
            export_path,
            exact,
            &mut first_human,
        )?)
    } else {
        None
    };
    let checkpoint_fail = checkpoint.as_ref().is_some_and(|c| !c.result.is_pass());
    let head_fail = chain
        .head
        .as_ref()
        .is_some_and(|h| !h.signature_valid || !h.hash_match || !h.length_match);
    let missing_head_downgrade =
        !head_is_real && !entries.is_empty() && entries.iter().any(|e| e.prev_hash.is_some());
    let chain_break = break_count > 0 || head_fail || checkpoint_fail || missing_head_downgrade;

    Ok((chain, checkpoint, first_human, chain_break))
}

#[allow(clippy::too_many_arguments)]
fn collect_checkpoint_for_json(
    entries: &[crate::ledger::types::LedgerEntry],
    local_head: Option<&crate::ledger::types::ChainHead>,
    head_is_real: bool,
    computed_latest_hash: Option<&str>,
    _chain_length: i64,
    export_path: &Path,
    exact: bool,
    first_human: &mut Option<String>,
) -> Result<VerifyCheckpointJson> {
    #[cfg(not(feature = "export"))]
    {
        let _ = (
            entries,
            local_head,
            head_is_real,
            computed_latest_hash,
            _chain_length,
            export_path,
            exact,
        );
        first_human.get_or_insert_with(|| {
            "verify --against-export requires the export feature; rebuild with --features export"
                .to_string()
        });
        return Ok(VerifyCheckpointJson {
            compared: true,
            mode: if exact {
                "exact".to_string()
            } else {
                "extendsOrEquals".to_string()
            },
            result: crate::ledger::chain_checkpoint::CheckpointResultKind::Diverges,
        });
    }

    #[cfg(feature = "export")]
    {
        use crate::ledger::chain_checkpoint::{
            CheckpointMode, CheckpointResultKind, classify_against_export, load_checkpoint_head,
            ordered_local_for_head, ordered_local_for_head_with_head,
        };

        let mode_label = if exact {
            "exact".to_string()
        } else {
            "extendsOrEquals".to_string()
        };
        let export_head = match load_checkpoint_head(export_path) {
            Ok(h) => h,
            Err(e) => {
                first_human.get_or_insert_with(|| format!("{e}"));
                return Ok(VerifyCheckpointJson {
                    compared: true,
                    mode: mode_label,
                    result: CheckpointResultKind::Diverges,
                });
            }
        };
        if entries.is_empty() {
            first_human.get_or_insert_with(|| {
                format!(
                    "Local ledger is empty but export shows {} linked entries (rollback/wipe detected).",
                    export_head.length
                )
            });
            return Ok(VerifyCheckpointJson {
                compared: true,
                mode: mode_label,
                result: CheckpointResultKind::Diverges,
            });
        }

        let local_head = if let Some(h) = local_head {
            h.clone()
        } else {
            let any_prev = entries.iter().any(|e| e.prev_hash.is_some());
            if any_prev {
                first_human.get_or_insert_with(|| {
                    "Chain head is missing but entries have chain links (downgrade detected)"
                        .to_string()
                });
                return Ok(VerifyCheckpointJson {
                    compared: true,
                    mode: mode_label,
                    result: CheckpointResultKind::Diverges,
                });
            }
            match crate::export::soc2::synthesize_chain_head(entries) {
                Some(h) => h,
                None => {
                    first_human.get_or_insert_with(|| {
                        "No local chain head and no entries to compare against export".to_string()
                    });
                    return Ok(VerifyCheckpointJson {
                        compared: true,
                        mode: mode_label,
                        result: CheckpointResultKind::Diverges,
                    });
                }
            }
        };

        if head_is_real {
            let computed = computed_latest_hash.unwrap_or("");
            if computed != local_head.latest_entry_hash {
                first_human.get_or_insert_with(|| {
                    format!(
                        "Chain head mismatch: computed latest entry hash {} does not match stored head {} (local chain altered).",
                        computed, local_head.latest_entry_hash
                    )
                });
            }
        }

        let ordered = if head_is_real {
            ordered_local_for_head_with_head(entries, Some(&local_head))
        } else {
            ordered_local_for_head(entries)
        };
        let mode = if exact {
            CheckpointMode::Exact
        } else {
            CheckpointMode::Checkpoint
        };
        match classify_against_export(&ordered, &local_head, &export_head, mode) {
            Ok(kind) => Ok(VerifyCheckpointJson {
                compared: true,
                mode: mode_label,
                result: kind,
            }),
            Err((kind, msg)) => {
                first_human.get_or_insert(msg);
                Ok(VerifyCheckpointJson {
                    compared: true,
                    mode: mode_label,
                    result: kind,
                })
            }
        }
    }
}

#[cfg(test)]
mod sig_entry_stream_tests {
    use super::{
        SignatureAggregateCounts, format_signature_completion_line,
        format_signature_success_line_colored, format_summary_line_colored,
    };
    use std::io::{self, Write};
    use std::sync::{Arc, Mutex};
    use tracing::Level;
    use tracing_subscriber::Layer;
    use tracing_subscriber::fmt;
    use tracing_subscriber::fmt::writer::MakeWriter;
    use tracing_subscriber::layer::SubscriberExt;
    use tracing_subscriber::util::SubscriberInitExt;

    /// DoD-1: under force-off, signature aggregate + success contain no ESC.
    /// Formats with `Stream::Stdout` (stream-aware; not merged 2>&1).
    #[test]
    fn signature_summary_force_off_has_no_esc() {
        owo_colors::set_override(false);
        let aggregates = SignatureAggregateCounts {
            valid: 3,
            invalid: 1,
            skipped: 2,
            federated_skip: 0,
            unsigned_fail: 0,
        };
        let summary = format_summary_line_colored(&aggregates);
        let success = format_signature_success_line_colored();
        assert!(
            !summary.contains('\u{1b}'),
            "summary must be ESC-free under set_override(false): {summary:?}"
        );
        assert!(
            !success.contains('\u{1b}'),
            "success must be ESC-free under set_override(false): {success:?}"
        );
        assert!(summary.contains("3 valid"));
        assert!(summary.contains("1 invalid"));
        assert_eq!(
            summary,
            format!(
                "\nSignature verification summary: {}.",
                aggregates.summary_counts_fragment()
            )
        );
        assert!(success.contains("All signature validations passed"));
        owo_colors::unset_override();
    }

    /// DoD-1: force-on may colour (Stdout stream path still applies styles).
    #[test]
    fn signature_summary_force_on_may_colour() {
        owo_colors::set_override(true);
        let aggregates = SignatureAggregateCounts {
            valid: 1,
            invalid: 1,
            skipped: 0,
            federated_skip: 0,
            unsigned_fail: 0,
        };
        let summary = format_summary_line_colored(&aggregates);
        let success = format_signature_success_line_colored();
        assert!(
            summary.contains('\u{1b}'),
            "summary should colour under set_override(true): {summary:?}"
        );
        assert!(
            success.contains('\u{1b}'),
            "success should colour under set_override(true): {success:?}"
        );
        // Stream-aware: format helpers hard-code Stream::Stdout (aggregate/success
        // land on cli_summary info! → stdout). Mis-pairing would still "colour"
        // under global override, so this pins the helper API + force-on path.
        let _ = StreamStdoutMarker;
        owo_colors::unset_override();
    }

    #[test]
    fn signature_assurance_success_line_unknown_key_is_uncolored() {
        let unknown = format_signature_completion_line(1);
        assert_eq!(
            unknown,
            "VALID (unknown key). Crypto-valid signatures are not a trusted pin."
        );
        assert!(
            !unknown.contains('\u{1b}'),
            "unknown-key notice must be uncolored: {unknown:?}"
        );
        let known = format_signature_completion_line(0);
        assert!(
            known.contains("All signature validations passed"),
            "{known:?}"
        );
    }

    /// Compile-time / doc marker that signature colour uses Stdout (not Stderr).
    struct StreamStdoutMarker;

    #[derive(Clone, Default)]
    struct BufWriter {
        buf: Arc<Mutex<Vec<u8>>>,
    }

    impl<'a> MakeWriter<'a> for BufWriter {
        type Writer = BufGuard;
        fn make_writer(&'a self) -> Self::Writer {
            BufGuard {
                buf: Arc::clone(&self.buf),
            }
        }
    }

    struct BufGuard {
        buf: Arc<Mutex<Vec<u8>>>,
    }

    impl Write for BufGuard {
        fn write(&mut self, data: &[u8]) -> io::Result<usize> {
            self.buf
                .lock()
                .map_err(|e| io::Error::other(e.to_string()))?
                .extend_from_slice(data);
            Ok(data.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    /// DoD-6 dual-run with real filter levels (0100 four-state):
    /// product default / quiet are INFO (aggregate only); verbose is DEBUG
    /// (per-entry + aggregate). Aggregate counts fragment is identical.
    #[test]
    fn aggregate_summary_under_default_quiet_and_verbose_filters() {
        let counts = SignatureAggregateCounts {
            valid: 4,
            invalid: 1,
            skipped: 2,
            federated_skip: 0,
            unsigned_fail: 0,
        };
        let fragment = counts.summary_counts_fragment();

        let capture = |max: Level| -> String {
            let buf = BufWriter::default();
            let capture = Arc::clone(&buf.buf);
            let layer = fmt::layer()
                .with_writer(buf)
                .without_time()
                .with_target(false)
                .with_level(false)
                .with_filter(tracing_subscriber::filter::filter_fn(move |meta| {
                    meta.target() == "cli_summary" && *meta.level() <= max
                }));
            let _guard = tracing_subscriber::registry().with(layer).set_default();
            // Per-entry detail (production uses debug!).
            tracing::debug!(target: "cli_summary", "  [VALID] TX aaaaaaaa");
            tracing::debug!(target: "cli_summary", "  [SKIP] TX bbbbbbbb");
            // Aggregate (production uses info!).
            tracing::info!(
                target: "cli_summary",
                "Signature verification summary: {fragment}."
            );
            String::from_utf8_lossy(&capture.lock().unwrap()).to_string()
        };

        // Product default and --quiet both use INFO (0100).
        let default_out = capture(Level::INFO);
        let quiet_out = capture(Level::INFO);
        let verbose_out = capture(Level::DEBUG);

        assert!(
            default_out.contains(&fragment),
            "default must show aggregate; out={default_out:?}"
        );
        assert!(
            quiet_out.contains(&fragment),
            "quiet must show same aggregate; out={quiet_out:?}"
        );
        assert!(
            verbose_out.contains(&fragment),
            "verbose must show aggregate; out={verbose_out:?}"
        );
        assert!(
            !default_out.contains("[VALID]") && !default_out.contains("[SKIP]"),
            "default (INFO) must hide per-entry detail; out={default_out:?}"
        );
        assert!(
            !quiet_out.contains("[VALID]") && !quiet_out.contains("[SKIP]"),
            "quiet must hide per-entry detail; out={quiet_out:?}"
        );
        assert!(
            verbose_out.contains("[VALID]"),
            "verbose (DEBUG) must show per-entry detail; out={verbose_out:?}"
        );

        // Parse counts from aggregate lines — must match exactly.
        fn parse_counts(s: &str) -> Option<(usize, usize, usize, usize)> {
            let line = s
                .lines()
                .find(|l| l.contains("Signature verification summary"))?;
            let after = line.split("summary: ").nth(1)?;
            let parts: Vec<&str> = after.split(',').collect();
            if parts.len() < 4 {
                return None;
            }
            let num = |p: &str| -> Option<usize> { p.split_whitespace().next()?.parse().ok() };
            Some((
                num(parts[0])?,
                num(parts[1])?,
                num(parts[2])?,
                num(parts[3].trim_end_matches('.'))?,
            ))
        }
        let d = parse_counts(&default_out).expect("default aggregate parse");
        let q = parse_counts(&quiet_out).expect("quiet aggregate parse");
        let v = parse_counts(&verbose_out).expect("verbose aggregate parse");
        assert_eq!(d, q, "DoD-6 dual-run: aggregate counts must match");
        assert_eq!(d, v, "verbose aggregate counts must match default");
        assert_eq!(d, (4, 1, 2, 0));
    }
}

#[cfg(test)]
mod sig_exit_tests {
    use super::sig_exit;

    /// Drain any leftover code from a prior test in the same process (defensive;
    /// nextest runs tests in separate processes by default).
    fn drain() {
        let _ = sig_exit::take_requested_exit_code();
    }

    #[test]
    fn pure_unsigned_sets_exit_3() {
        drain();
        sig_exit::request_exit(sig_exit::UNSIGNED);
        assert_eq!(
            sig_exit::take_requested_exit_code(),
            Some(sig_exit::UNSIGNED)
        );
        assert_eq!(sig_exit::UNSIGNED, 3);
        // Take resets so main sees the code once.
        assert_eq!(sig_exit::take_requested_exit_code(), None);
    }

    #[test]
    fn invalid_or_chain_sets_exit_1() {
        drain();
        sig_exit::request_exit(sig_exit::INVALID_OR_CHAIN);
        assert_eq!(
            sig_exit::take_requested_exit_code(),
            Some(sig_exit::INVALID_OR_CHAIN)
        );
        assert_eq!(sig_exit::INVALID_OR_CHAIN, 1);
        assert_eq!(sig_exit::take_requested_exit_code(), None);
    }

    #[test]
    fn take_when_empty_is_none() {
        drain();
        assert_eq!(sig_exit::take_requested_exit_code(), None);
    }

    #[test]
    fn request_is_first_write_wins() {
        // Production call sites only request once per failure path; first code
        // sticks so mixed invalid+unsigned paths that request INVALID first
        // keep exit 1, while pure-unsigned paths request 3 only.
        drain();
        sig_exit::request_exit(sig_exit::UNSIGNED);
        sig_exit::request_exit(sig_exit::INVALID_OR_CHAIN);
        assert_eq!(
            sig_exit::take_requested_exit_code(),
            Some(sig_exit::UNSIGNED)
        );
    }
}

#[cfg(test)]
mod verify_signatures_json_collect_tests {
    use super::*;
    use crate::commands::verify::diagnostic::{
        AssuranceState, ChainBreakKind, VerifyAdoptionJson, VerifyAssuranceJson,
        cap_sorted_invalid_samples, signature_assurance,
    };
    use crate::ledger::crypto::compute_entry_hash_for_entry;
    use crate::ledger::types::{Category, ChangeType, EntryType, LedgerEntry};

    fn entry(tx: &str, prev: Option<&str>, origin: &str) -> LedgerEntry {
        LedgerEntry {
            id: 0,
            tx_id: tx.to_string(),
            category: Category::Feature,
            entry_type: EntryType::Implementation,
            entity: "e".into(),
            entity_normalized: "e".into(),
            change_type: ChangeType::Modify,
            summary: "s".into(),
            reason: "r".into(),
            is_breaking: false,
            committed_at: format!("2026-01-0{}T00:00:00Z", tx.chars().last().unwrap_or('1')),
            verification_status: None,
            verification_basis: None,
            outcome_notes: None,
            origin: origin.into(),
            trace_id: None,
            signature: None,
            public_key: None,
            risk: None,
            related_tickets: None,
            author: "a".into(),
            observed: None,
            prev_hash: prev.map(|s| s.to_string()),
            sig_version: 2,
        }
    }

    #[test]
    fn extra_genesis_increments_chain_not_invalid() {
        let a = entry("tx1", None, "LOCAL");
        let a_hash = compute_entry_hash_for_entry(&a).expect("hash");
        let b = entry("tx2", Some(&a_hash), "LOCAL");
        let extra = entry("tx9", None, "LOCAL");
        let sigs =
            tally_signatures_dimension(&[a.clone(), b.clone(), extra.clone()], false, &[], 1);
        assert_eq!(sigs.invalid, 0, "extra-genesis is not invalid crypto");
        let (chain, checkpoint, _, _) = collect_chain_and_checkpoint_for_json(
            &[a, b, extra],
            None,
            None,
            false,
            true,
            false,
            &[],
            1,
        )
        .unwrap();
        assert!(checkpoint.is_none());
        assert!(chain.checked);
        assert!(chain.extra_genesis_count >= 1);
        assert!(
            chain
                .breaks
                .iter()
                .any(|b| matches!(b.kind, ChainBreakKind::ExtraGenesis)),
            "expected extraGenesis kind: {:?}",
            chain.breaks
        );
        assert_eq!(sigs.invalid, 0);
    }

    #[test]
    fn collect_then_emit_records_fork_and_orphan_kinds() {
        let a = entry("tx1", None, "LOCAL");
        let a_hash = compute_entry_hash_for_entry(&a).expect("hash");
        let b = entry("tx2", Some(&a_hash), "LOCAL");
        let c = entry("tx3", Some(&a_hash), "LOCAL");
        let orphan = entry("tx4", Some("missing-parent"), "LOCAL");
        let (chain, checkpoint, first, broke) = collect_chain_and_checkpoint_for_json(
            &[a, b, c, orphan],
            None,
            None,
            false,
            false,
            false,
            &[],
            1,
        )
        .unwrap();
        assert!(
            checkpoint.is_none(),
            "checkpoint only with --against-export"
        );
        assert!(broke);
        assert!(first.is_some(), "human first-break string kept for !json");
        let kinds: Vec<_> = chain.breaks.iter().map(|b| b.kind).collect();
        assert!(
            kinds.contains(&ChainBreakKind::Fork),
            "expected fork kind: {kinds:?}"
        );
        assert!(
            kinds.contains(&ChainBreakKind::Orphan),
            "expected orphan kind: {kinds:?}"
        );
    }

    #[test]
    fn trust_unknown_key_is_not_invalid_when_pin_empty() {
        let tmp = tempfile::tempdir().unwrap();
        let keys_dir = tmp.path().join("keys");
        std::fs::create_dir_all(&keys_dir).unwrap();
        let mut a = entry("tx1", None, "LOCAL");
        a.committed_at = "2026-01-01T00:00:00Z".into();
        let input = crate::ledger::crypto::LedgerSignInput::from_entry(&a);
        let (sig, pk) = crate::ledger::crypto::sign_ledger_entry_in_v2(&keys_dir, &input).unwrap();
        a.signature = sig;
        a.public_key = pk;
        let sigs = tally_signatures_dimension(&[a], false, &[], 2);
        assert_eq!(sigs.invalid, 0);
        assert!(sigs.trust.pin_empty);
        assert_eq!(sigs.trust.unknown_key, 1);
        assert_eq!(sigs.trust.trusted, 0);
    }

    /// An entry signed where it was `LOCAL`, as it is stored after team sync.
    fn signed_peer_entry(keys_dir: &std::path::Path) -> LedgerEntry {
        let mut entry = entry("tx1", None, "PEER");
        let input = crate::ledger::crypto::LedgerSignInput::from_entry(&entry);
        let (signature, public_key) =
            crate::ledger::crypto::sign_ledger_entry_in_v2(keys_dir, &input).unwrap();
        entry.signature = signature;
        entry.public_key = public_key;
        entry
    }

    /// 0841: the policy of this machine is not applied to synced entries.
    #[test]
    fn synced_entries_are_checked_without_local_policy() {
        let tmp = tempfile::tempdir().unwrap();
        let signed = signed_peer_entry(tmp.path());
        let mut unsigned = entry("tx2", None, "PEER");
        unsigned.signature = None;
        let other_key = vec!["11".repeat(32)];

        // Signing required, a minimum version above the entry, a pin list
        // without its key.
        let sigs = tally_signatures_dimension(&[signed, unsigned], true, &other_key, 3);

        assert_eq!((sigs.valid, sigs.invalid, sigs.unsigned), (1, 0, 0));
        assert_eq!(sigs.federated_skip, 1);
        assert_eq!((sigs.trust.trusted, sigs.trust.unknown_key), (0, 0));
    }

    #[test]
    fn check_of_an_entry_of_another_origin() {
        let tmp = tempfile::tempdir().unwrap();
        let signed = signed_peer_entry(tmp.path());
        let with = |edit: fn(&mut LedgerEntry)| {
            let mut entry = signed.clone();
            edit(&mut entry);
            check_foreign_entry(&entry)
        };

        assert_eq!(with(|_| {}), ForeignCheck::Verified);
        assert_eq!(with(|e| e.summary = "edited".into()), ForeignCheck::Damaged);
        assert_eq!(with(|e| e.public_key = None), ForeignCheck::Unsigned);
        assert_eq!(
            with(|e| {
                e.author = "unknown".into();
                e.sig_version = 1;
            }),
            ForeignCheck::AuthorNotKept
        );
        assert_eq!(
            with(|e| e.origin = "SIBLING".into()),
            ForeignCheck::LinkedProject
        );
        assert_eq!(
            with(|e| e.origin = "FEDERATED".into()),
            ForeignCheck::OtherOrigin
        );
    }

    #[test]
    fn invalid_samples_sorted_and_capped() {
        let samples = cap_sorted_invalid_samples(vec!["z".into(), "a".into(), "a".into()]);
        assert_eq!(samples, vec!["a".to_string(), "z".to_string()]);
    }

    #[test]
    fn invalid_crypto_tallies_invalid_not_chain() {
        let mut a = entry("tx-bad", None, "LOCAL");
        a.signature = Some("00".repeat(64));
        a.public_key = Some("11".repeat(32));
        let sigs = tally_signatures_dimension(&[a.clone()], false, &[], 2);
        assert!(
            sigs.invalid >= 1,
            "garbage sig+pub must be invalid crypto: {sigs:?}"
        );
        assert!(
            sigs.invalid_samples.iter().any(|id| id == "tx-bad"),
            "invalidSamples: {:?}",
            sigs.invalid_samples
        );
        let (chain, checkpoint, _, _) =
            collect_chain_and_checkpoint_for_json(&[a], None, None, false, false, false, &[], 1)
                .unwrap();
        assert!(checkpoint.is_none());
        assert_eq!(
            chain.extra_genesis_count, 0,
            "invalid crypto is not extra-genesis"
        );
    }

    #[test]
    fn checkpoint_empty_local_vs_export_is_diverges() {
        let tmp = tempfile::tempdir().unwrap();
        let export_path = tmp.path().join("head.json");
        std::fs::write(
            &export_path,
            r#"{
  "latest_entry_hash": "abc",
  "genesis": "2026-01-01T00:00:00Z",
  "length": 4,
  "head_signature": null,
  "head_public_key": null,
  "updated_at": "2026-01-01T00:00:00Z"
}"#,
        )
        .unwrap();
        let (chain, checkpoint, first, broke) = collect_chain_and_checkpoint_for_json(
            &[],
            None,
            Some(export_path.as_path()),
            false,
            true,
            false,
            &[],
            1,
        )
        .unwrap();
        let checkpoint = checkpoint.expect("checkpoint object when --against-export");
        assert!(checkpoint.compared);
        assert_eq!(checkpoint.mode, "extendsOrEquals");
        assert_eq!(
            checkpoint.result,
            crate::ledger::chain_checkpoint::CheckpointResultKind::Diverges
        );
        assert!(broke);
        assert!(first.is_some());
        let _ = chain;
    }

    #[test]
    fn checkpoint_live_advance_is_extends_and_pass() {
        let a = entry("tx1", None, "LOCAL");
        let a_hash = compute_entry_hash_for_entry(&a).expect("hash");
        let b = entry("tx2", Some(&a_hash), "LOCAL");
        let b_hash = compute_entry_hash_for_entry(&b).expect("hash");
        let genesis = "2026-01-01T00:00:00Z".to_string();
        let tmp = tempfile::tempdir().unwrap();
        let keys = tmp.path().join("keys");
        std::fs::create_dir_all(&keys).unwrap();
        let (head_sig, head_pub) =
            crate::ledger::crypto::sign_chain_head(&keys, &b_hash, &genesis, 2).unwrap();
        let export_path = tmp.path().join("head.json");
        let export = serde_json::json!({
            "latest_entry_hash": a_hash,
            "genesis": genesis,
            "length": 1,
            "head_signature": null,
            "head_public_key": null,
            "updated_at": genesis,
        });
        std::fs::write(&export_path, serde_json::to_string(&export).unwrap()).unwrap();
        let local = crate::ledger::types::ChainHead {
            latest_entry_hash: b_hash,
            genesis: genesis.clone(),
            length: 2,
            head_signature: head_sig,
            head_public_key: head_pub,
            updated_at: "2026-01-01T00:00:01Z".into(),
        };
        let (chain, checkpoint, first, broke) = collect_chain_and_checkpoint_for_json(
            &[a.clone(), b.clone()],
            Some(&local),
            Some(export_path.as_path()),
            false,
            false,
            false,
            &[],
            1,
        )
        .unwrap();
        let checkpoint = checkpoint.expect("checkpoint object when --against-export");
        assert_eq!(
            checkpoint.result,
            crate::ledger::chain_checkpoint::CheckpointResultKind::Extends
        );
        assert!(
            checkpoint.result.is_pass(),
            "extends is success (human exit 0)"
        );
        assert!(!broke, "clean extend is not a chain break: first={first:?}");
        assert!(first.is_none());
        let exit = sig_exit::decide_signature_exit(0, 0, broke);
        let ok = exit == sig_exit::OK && checkpoint.result.is_pass();
        assert!(ok);
        assert_eq!(exit, sig_exit::OK);
        assert!(chain.checked);
        let (payload, _) = build_verify_signatures_json(
            &[a, b],
            Some(&local),
            true,
            true,
            Some(export_path.as_path()),
            false,
            false,
            &[],
            1,
            false,
        )
        .unwrap();
        let json = payload.to_json_string().unwrap();
        assert!(json.contains("\"kind\": \"verifySignatures\""));
        assert!(payload.ok);
        assert_eq!(payload.exit_code, 0);
        assert_eq!(
            payload.checkpoint.as_ref().map(|c| c.result),
            Some(crate::ledger::chain_checkpoint::CheckpointResultKind::Extends)
        );
    }

    #[test]
    fn one_payload_invalid_head_sig_is_chain_not_crypto() {
        let a = entry("tx1", None, "LOCAL");
        let a_hash = compute_entry_hash_for_entry(&a).expect("hash");
        let local = crate::ledger::types::ChainHead {
            latest_entry_hash: a_hash,
            genesis: "2026-01-01T00:00:00Z".into(),
            length: 1,
            head_signature: Some("00".repeat(64)),
            head_public_key: Some("11".repeat(32)),
            updated_at: "2026-01-01T00:00:00Z".into(),
        };
        let (payload, first) = build_verify_signatures_json(
            &[a],
            Some(&local),
            true,
            true,
            None,
            false,
            false,
            &[],
            1,
            false,
        )
        .unwrap();
        let json = payload.to_json_string().unwrap();
        assert!(json.contains("\"kind\": \"verifySignatures\""));
        assert_eq!(payload.signatures.invalid, 0);
        assert!(!payload.ok);
        assert_eq!(payload.exit_code, sig_exit::INVALID_OR_CHAIN);
        assert!(first.is_some());
        assert!(
            first
                .as_deref()
                .unwrap_or("")
                .contains("Chain head signature"),
            "{first:?}"
        );
        let head = payload
            .chain
            .head
            .as_ref()
            .expect("stored head → chain.head");
        assert!(
            !head.signature_valid,
            "invalid head sig is chain.head, not breaks"
        );
        assert!(head.hash_match);
        assert!(head.length_match);
        assert!(
            json.contains("\"signatureValid\": false"),
            "omit-empty chain.head must surface head-sig fail: {json}"
        );
        assert!(payload.chain.breaks.is_empty());
        assert_eq!(payload.chain.break_count, 0);
    }

    #[test]
    fn one_payload_extra_genesis_and_fork_serialize() {
        let a = entry("tx1", None, "LOCAL");
        let a_hash = compute_entry_hash_for_entry(&a).expect("hash");
        let b = entry("tx2", Some(&a_hash), "LOCAL");
        let extra = entry("tx9", None, "LOCAL");
        let (payload, _) = build_verify_signatures_json(
            &[a, b, extra],
            None,
            true,
            true,
            None,
            false,
            false,
            &[],
            1,
            false,
        )
        .unwrap();
        let json = payload.to_json_string().unwrap();
        assert!(json.contains("\"kind\": \"verifySignatures\""));
        assert!(json.contains("extraGenesis") || json.contains("\"extraGenesisCount\""));
        assert_eq!(payload.signatures.invalid, 0);
        assert!(!payload.ok);
        assert_eq!(payload.exit_code, 1);
        assert!(payload.chain.checked);
        assert!(payload.chain.extra_genesis_count >= 1);
        assert!(
            payload.chain.head.is_none(),
            "no stored head → omit chain.head"
        );
        assert!(!json.contains("\"signatureValid\""));
    }

    fn signed_head(latest: &str, genesis: &str, length: i64) -> crate::ledger::types::ChainHead {
        let tmp = tempfile::tempdir().expect("tempdir");
        let keys = tmp.path().join("keys");
        std::fs::create_dir_all(&keys).expect("keys dir");
        let (head_sig, head_pub) =
            crate::ledger::crypto::sign_chain_head(&keys, latest, genesis, length)
                .expect("sign head");
        crate::ledger::types::ChainHead {
            latest_entry_hash: latest.to_string(),
            genesis: genesis.to_string(),
            length,
            head_signature: head_sig,
            head_public_key: head_pub,
            updated_at: genesis.to_string(),
        }
    }

    #[test]
    fn signatures_json_unsigned_required_plus_chain_stays_exit_3() {
        let a = entry("tx1", None, "LOCAL");
        let a_hash = compute_entry_hash_for_entry(&a).expect("hash");
        let genesis = "2026-01-01T00:00:00Z";
        let local = signed_head(&a_hash, genesis, 1);
        let (payload, _) = build_verify_signatures_json(
            &[a],
            Some(&local),
            true,
            true,
            None,
            false,
            true,
            &[],
            1,
            false,
        )
        .expect("payload");
        assert_eq!(payload.exit_code, sig_exit::UNSIGNED);
        assert!(!payload.ok);
        assert!(payload.signatures.unsigned > 0);
        assert_eq!(payload.chain.break_count, 0);
    }

    #[test]
    fn signatures_json_unsigned_plus_extra_genesis_stays_exit_1() {
        let a = entry("tx1", None, "LOCAL");
        let a_hash = compute_entry_hash_for_entry(&a).expect("hash");
        let b = entry("tx2", Some(&a_hash), "LOCAL");
        let extra = entry("tx9", None, "LOCAL");
        let (payload, _) = build_verify_signatures_json(
            &[a, b, extra],
            None,
            true,
            true,
            None,
            false,
            true,
            &[],
            1,
            false,
        )
        .expect("payload");
        assert_eq!(payload.exit_code, sig_exit::INVALID_OR_CHAIN);
        assert!(!payload.ok);
        assert!(payload.signatures.unsigned > 0);
        assert!(payload.chain.break_count > 0);
    }

    #[test]
    fn signatures_json_head_hash_mismatch_stays_exit_1() {
        let a = entry("tx1", None, "LOCAL");
        let genesis = "2026-01-01T00:00:00Z";
        let dummy = "ab".repeat(32);
        let local = signed_head(&dummy, genesis, 1);
        let (payload, _) = build_verify_signatures_json(
            &[a],
            Some(&local),
            true,
            true,
            None,
            false,
            false,
            &[],
            1,
            false,
        )
        .expect("payload");
        let head = payload.chain.head.as_ref().expect("stored head");
        assert!(head.signature_valid, "sig is over the stored dummy hash");
        assert!(!head.hash_match);
        assert!(head.length_match);
        assert_eq!(payload.exit_code, sig_exit::INVALID_OR_CHAIN);
        assert!(!payload.ok);
    }

    #[test]
    fn signatures_json_head_length_mismatch_stays_exit_1() {
        let a = entry("tx1", None, "LOCAL");
        let a_hash = compute_entry_hash_for_entry(&a).expect("hash");
        let genesis = "2026-01-01T00:00:00Z";
        let local = signed_head(&a_hash, genesis, 99);
        let (payload, _) = build_verify_signatures_json(
            &[a],
            Some(&local),
            true,
            true,
            None,
            false,
            false,
            &[],
            1,
            false,
        )
        .expect("payload");
        let head = payload.chain.head.as_ref().expect("stored head");
        assert!(head.signature_valid, "sig is over stored length 99");
        assert!(head.hash_match);
        assert!(!head.length_match);
        assert_eq!(payload.exit_code, sig_exit::INVALID_OR_CHAIN);
        assert!(!payload.ok);
    }

    #[test]
    fn signatures_json_missing_head_downgrade_is_chain_break_exit_1() {
        let a = entry("tx1", None, "LOCAL");
        let a_hash = compute_entry_hash_for_entry(&a).expect("hash");
        let b = entry("tx2", Some(&a_hash), "LOCAL");
        let (payload, first) = build_verify_signatures_json(
            &[a, b],
            None,
            true,
            true,
            None,
            false,
            false,
            &[],
            1,
            false,
        )
        .expect("payload");
        assert_eq!(payload.exit_code, sig_exit::INVALID_OR_CHAIN);
        assert!(!payload.ok);
        assert!(payload.chain.head.is_none());
        assert!(
            first
                .as_deref()
                .unwrap_or("")
                .contains("downgrade detected"),
            "{first:?}"
        );
    }

    #[test]
    fn signatures_json_invalid_crypto_plus_chain_stays_exit_1() {
        let mut a = entry("tx-bad", None, "LOCAL");
        a.signature = Some("00".repeat(64));
        a.public_key = Some("11".repeat(32));
        let a_hash = compute_entry_hash_for_entry(&a).expect("hash");
        let genesis = "2026-01-01T00:00:00Z";
        let local = signed_head(&a_hash, genesis, 1);
        let (payload, first) = build_verify_signatures_json(
            &[a],
            Some(&local),
            true,
            true,
            None,
            false,
            false,
            &[],
            2,
            false,
        )
        .expect("payload");
        assert_eq!(payload.exit_code, sig_exit::INVALID_OR_CHAIN);
        assert!(!payload.ok);
        assert_eq!(payload.chain.break_count, 0);
        assert!(payload.signatures.invalid >= 1);
        let head = payload.chain.head.as_ref().expect("stored head");
        assert!(head.signature_valid);
        assert!(head.hash_match);
        assert!(head.length_match);
        assert!(
            first
                .as_deref()
                .unwrap_or("")
                .contains("Signature verification failed"),
            "walk must set first_human for Invalid so dropping it from chain_break is pinned: {first:?}"
        );
    }

    #[test]
    fn collect_chain_and_checkpoint_for_json_chain_break_ignores_signature_only_first_human() {
        let src = include_str!("signatures.rs");
        let start = src
            .find("fn collect_chain_and_checkpoint_for_json(")
            .expect("collect_chain_and_checkpoint_for_json must exist");
        let after = &src[start..];
        let next_fn = after
            .find("fn collect_checkpoint_for_json")
            .expect("collect_checkpoint_for_json must follow");
        let body = &after[..next_fn];
        assert!(
            body.contains("head_fail"),
            "chain_break must use head_fail: missing token"
        );
        assert!(
            body.contains("missing_head_downgrade"),
            "chain_break must use missing_head_downgrade: missing token"
        );
        assert!(
            !body.contains("first_human.is_some()"),
            "collect-fn slice must not treat first_human as chain_break"
        );
    }

    fn entry_at(tx: &str, prev: Option<&str>, committed_at: &str) -> LedgerEntry {
        let mut row = entry(tx, prev, "LOCAL");
        row.committed_at = committed_at.to_string();
        row.signature = Some("sig".to_string());
        row.public_key = Some("pk".to_string());
        row
    }

    fn older_null_plus_three() -> (Vec<LedgerEntry>, crate::ledger::types::ChainHead) {
        let older = entry_at("tx-old", None, "2026-06-27T00:00:00Z");
        let genesis = entry_at("tx-g", None, "2026-07-11T00:00:00Z");
        let g_hash = compute_entry_hash_for_entry(&genesis).expect("hash genesis");
        let mid = entry_at("tx-m", Some(&g_hash), "2026-07-12T00:00:00Z");
        let m_hash = compute_entry_hash_for_entry(&mid).expect("hash mid");
        let tip = entry_at("tx-t", Some(&m_hash), "2026-07-13T00:00:00Z");
        let t_hash = compute_entry_hash_for_entry(&tip).expect("hash tip");
        let head = signed_head(&t_hash, &genesis.committed_at, 3);
        (vec![older, genesis, mid, tip], head)
    }

    #[test]
    fn human_summary_names_signed_chain_and_extra_genesis() {
        let (entries, head) = older_null_plus_three();
        let err = verify_chain_integrity(
            &entries,
            Some(&head),
            None,
            false,
            false,
            false,
            &[],
            1,
            false,
            None,
        )
        .expect_err("extra genesis stays a chain failure");
        let msg = format!("{err}");
        assert!(msg.contains("Signed chain length 3"), "{msg}");
        assert!(msg.contains("head length 3"), "{msg}");
        assert!(msg.contains("1 extra genesis"), "{msg}");
        assert!(msg.contains("additional genesis"), "{msg}");
    }

    #[cfg(feature = "export")]
    #[test]
    fn against_export_extra_genesis_is_extends_or_match() {
        let (entries, head) = older_null_plus_three();
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("chain_head.json");
        std::fs::write(&path, serde_json::to_vec(&head).expect("encode head")).expect("write head");
        let (payload, _) = build_verify_signatures_json(
            &entries,
            Some(&head),
            false,
            true,
            Some(path.as_path()),
            false,
            false,
            &[],
            1,
            false,
        )
        .expect("payload");
        assert_eq!(payload.chain.linked_entries, 3);
        assert_eq!(payload.chain.extra_genesis_count, 1);
        let stored = payload.chain.head.as_ref().expect("head");
        assert!(stored.hash_match);
        assert!(stored.length_match);
        let checkpoint = payload.checkpoint.as_ref().expect("checkpoint");
        assert!(
            matches!(
                checkpoint.result,
                crate::ledger::chain_checkpoint::CheckpointResultKind::Match
                    | crate::ledger::chain_checkpoint::CheckpointResultKind::Extends
            ),
            "checkpoint {:?}",
            checkpoint.result
        );
        assert!(!payload.ok);
        assert_eq!(payload.exit_code, sig_exit::INVALID_OR_CHAIN);
        let rendered = payload.to_json_string().expect("json");
        assert!(!rendered.contains("rollback/tail-truncation"));
        assert!(!rendered.contains("Local chain has 1 linked entries"));
    }

    fn signed_unknown_entry() -> LedgerEntry {
        let tmp = tempfile::tempdir().unwrap();
        let keys_dir = tmp.path().join("keys");
        std::fs::create_dir_all(&keys_dir).unwrap();
        let mut row = entry("tx1", None, "LOCAL");
        row.committed_at = "2026-01-01T00:00:00Z".into();
        let input = crate::ledger::crypto::LedgerSignInput::from_entry(&row);
        let (sig, pk) = crate::ledger::crypto::sign_ledger_entry_in_v2(&keys_dir, &input).unwrap();
        row.signature = sig;
        row.public_key = pk;
        row
    }

    fn bare_assurance_payload(ok: bool) -> VerifySignaturesJson {
        VerifySignaturesJson {
            schema_version: 1,
            kind: verify_signatures_kind(),
            ok,
            exit_code: if ok {
                sig_exit::OK
            } else {
                sig_exit::INVALID_OR_CHAIN
            },
            strict: false,
            signatures: VerifySignaturesDimensionJson::unchecked(),
            chain: VerifyChainDimensionJson::unchecked(),
            checkpoint: None,
            adoption: None,
            assurance: VerifyAssuranceJson::default(),
        }
    }

    #[test]
    fn signature_assurance_unpinned_when_pin_empty() {
        let row = signed_unknown_entry();
        let (payload, _) = build_verify_signatures_json(
            &[row],
            None,
            true,
            false,
            None,
            false,
            false,
            &[],
            2,
            false,
        )
        .unwrap();
        assert!(payload.ok);
        assert_eq!(payload.exit_code, sig_exit::OK);
        assert_eq!(payload.signatures.invalid, 0);
        assert_eq!(payload.signatures.trust.unknown_key, 1);
        assert!(payload.signatures.trust.pin_empty);
        assert_eq!(payload.assurance.status, AssuranceState::Unpinned);
        assert_eq!(payload.assurance.validity, AssuranceState::Pass);
        assert_eq!(payload.assurance.trust, AssuranceState::Unpinned);
        assert_eq!(payload.assurance.chain, AssuranceState::NotRequested);
        assert_eq!(payload.assurance.checkpoint, AssuranceState::NotRequested);
    }

    #[test]
    fn signature_assurance_unknown_signer_when_pin_misses() {
        let row = signed_unknown_entry();
        let wrong = "11".repeat(32);
        let (payload, _) = build_verify_signatures_json(
            &[row],
            None,
            true,
            false,
            None,
            false,
            false,
            &[wrong],
            2,
            false,
        )
        .unwrap();
        assert!(payload.ok);
        assert_eq!(payload.exit_code, sig_exit::OK);
        assert_ne!(payload.exit_code, sig_exit::POLICY);
        assert_eq!(payload.assurance.status, AssuranceState::UnknownSigner);
        assert_eq!(payload.assurance.trust, AssuranceState::UnknownSigner);
        assert_eq!(payload.assurance.validity, AssuranceState::Pass);
    }

    #[test]
    fn signature_assurance_pass_when_pin_matches() {
        let row = signed_unknown_entry();
        let pin = row.public_key.clone().unwrap();
        let (payload, _) = build_verify_signatures_json(
            &[row],
            None,
            true,
            false,
            None,
            false,
            false,
            &[pin],
            2,
            false,
        )
        .unwrap();
        assert!(payload.ok);
        assert_eq!(payload.exit_code, sig_exit::OK);
        assert_eq!(payload.assurance.status, AssuranceState::Pass);
        assert_eq!(payload.assurance.trust, AssuranceState::Pass);
        assert_eq!(payload.assurance.chain, AssuranceState::NotRequested);
    }

    #[test]
    fn signature_assurance_chain_only_empty_is_pass() {
        let (payload, _) =
            build_verify_signatures_json(&[], None, false, true, None, false, false, &[], 1, false)
                .unwrap();
        assert!(payload.chain.checked);
        assert!(payload.ok);
        assert_eq!(payload.assurance.validity, AssuranceState::NotRequested);
        assert_eq!(payload.assurance.trust, AssuranceState::NotRequested);
        assert_eq!(payload.assurance.chain, AssuranceState::Pass);
        assert_eq!(payload.assurance.status, AssuranceState::Pass);
    }

    #[test]
    fn signature_assurance_missing_head_is_fail() {
        let a = entry("tx1", None, "LOCAL");
        let a_hash = compute_entry_hash_for_entry(&a).expect("hash");
        let b = entry("tx2", Some(&a_hash), "LOCAL");
        let (payload, _) = build_verify_signatures_json(
            &[a, b],
            None,
            true,
            true,
            None,
            false,
            false,
            &[],
            1,
            false,
        )
        .expect("payload");
        assert!(!payload.ok);
        assert_eq!(payload.exit_code, sig_exit::INVALID_OR_CHAIN);
        assert!(payload.chain.head.is_none());
        assert_eq!(payload.assurance.status, AssuranceState::Fail);
        assert_eq!(payload.assurance.chain, AssuranceState::Fail);
        assert_ne!(payload.assurance.validity, AssuranceState::NotRequested);
    }

    #[test]
    fn signature_assurance_head_sig_fail_is_chain_fail() {
        let a = entry("tx1", None, "LOCAL");
        let a_hash = compute_entry_hash_for_entry(&a).expect("hash");
        let local = crate::ledger::types::ChainHead {
            latest_entry_hash: a_hash,
            genesis: "2026-01-01T00:00:00Z".into(),
            length: 1,
            head_signature: Some("00".repeat(64)),
            head_public_key: Some("11".repeat(32)),
            updated_at: "2026-01-01T00:00:00Z".into(),
        };
        let (payload, _) = build_verify_signatures_json(
            &[a],
            Some(&local),
            true,
            true,
            None,
            false,
            false,
            &[],
            1,
            false,
        )
        .unwrap();
        assert_eq!(payload.signatures.invalid, 0);
        assert!(!payload.ok);
        assert_eq!(payload.exit_code, sig_exit::INVALID_OR_CHAIN);
        assert_eq!(payload.assurance.validity, AssuranceState::Pass);
        assert_eq!(payload.assurance.chain, AssuranceState::Fail);
        assert_eq!(payload.assurance.status, AssuranceState::Fail);
    }

    #[test]
    fn signature_assurance_unsigned_required_stays_exit_3() {
        let a = entry("tx1", None, "LOCAL");
        let a_hash = compute_entry_hash_for_entry(&a).expect("hash");
        let genesis = "2026-01-01T00:00:00Z";
        let local = signed_head(&a_hash, genesis, 1);
        let (payload, _) = build_verify_signatures_json(
            &[a],
            Some(&local),
            true,
            true,
            None,
            false,
            true,
            &[],
            1,
            false,
        )
        .expect("payload");
        assert_eq!(payload.exit_code, sig_exit::UNSIGNED);
        assert!(!payload.ok);
        assert!(payload.signatures.unsigned > 0);
        assert_eq!(payload.chain.break_count, 0);
        let head = payload.chain.head.as_ref().expect("stored head");
        assert!(head.signature_valid);
        assert!(head.hash_match);
        assert!(head.length_match);
        assert_eq!(payload.assurance.validity, AssuranceState::Fail);
        assert_eq!(payload.assurance.status, AssuranceState::Fail);
        assert_eq!(payload.assurance.chain, AssuranceState::Pass);
    }

    #[test]
    fn signature_assurance_invalid_crypto_is_fail() {
        let mut a = entry("tx-bad", None, "LOCAL");
        a.signature = Some("00".repeat(64));
        a.public_key = Some("11".repeat(32));
        let a_hash = compute_entry_hash_for_entry(&a).expect("hash");
        let genesis = "2026-01-01T00:00:00Z";
        let local = signed_head(&a_hash, genesis, 1);
        let (payload, _) = build_verify_signatures_json(
            &[a],
            Some(&local),
            true,
            true,
            None,
            false,
            false,
            &[],
            2,
            false,
        )
        .expect("payload");
        assert!(payload.signatures.invalid >= 1);
        assert!(!payload.ok);
        assert_eq!(payload.exit_code, sig_exit::INVALID_OR_CHAIN);
        assert_eq!(payload.chain.break_count, 0);
        let head = payload.chain.head.as_ref().expect("stored head");
        assert!(head.signature_valid);
        assert!(head.hash_match);
        assert!(head.length_match);
        assert_eq!(payload.assurance.validity, AssuranceState::Fail);
        assert_eq!(payload.assurance.status, AssuranceState::Fail);
        assert_eq!(payload.assurance.trust, AssuranceState::Unpinned);
        assert_eq!(payload.assurance.chain, AssuranceState::Pass);
    }

    #[test]
    fn signature_assurance_checkpoint_fail_is_not_a_chain_token() {
        let tmp = tempfile::tempdir().unwrap();
        let export_path = tmp.path().join("head.json");
        std::fs::write(
            &export_path,
            r#"{
  "latest_entry_hash": "abc",
  "genesis": "2026-01-01T00:00:00Z",
  "length": 4,
  "head_signature": null,
  "head_public_key": null,
  "updated_at": "2026-01-01T00:00:00Z"
}"#,
        )
        .unwrap();
        let (payload, _) = build_verify_signatures_json(
            &[],
            None,
            true,
            false,
            Some(export_path.as_path()),
            false,
            false,
            &[],
            1,
            false,
        )
        .unwrap();
        assert!(!payload.ok);
        assert_eq!(payload.chain.break_count, 0);
        assert!(payload.chain.head.is_none());
        assert_eq!(payload.chain.linked_entries, 0);
        assert_eq!(payload.assurance.checkpoint, AssuranceState::Fail);
        assert_eq!(payload.assurance.status, AssuranceState::Fail);
        assert_eq!(payload.assurance.chain, AssuranceState::Pass);
    }

    #[test]
    fn signature_assurance_extends_with_empty_pin_is_unpinned() {
        let a = entry("tx1", None, "LOCAL");
        let a_hash = compute_entry_hash_for_entry(&a).expect("hash");
        let b = entry("tx2", Some(&a_hash), "LOCAL");
        let b_hash = compute_entry_hash_for_entry(&b).expect("hash");
        let genesis = "2026-01-01T00:00:00Z".to_string();
        let tmp = tempfile::tempdir().unwrap();
        let keys = tmp.path().join("keys");
        std::fs::create_dir_all(&keys).unwrap();
        let (head_sig, head_pub) =
            crate::ledger::crypto::sign_chain_head(&keys, &b_hash, &genesis, 2).unwrap();
        let export_path = tmp.path().join("head.json");
        let export = serde_json::json!({
            "latest_entry_hash": a_hash,
            "genesis": genesis,
            "length": 1,
            "head_signature": null,
            "head_public_key": null,
            "updated_at": genesis,
        });
        std::fs::write(&export_path, serde_json::to_string(&export).unwrap()).unwrap();
        let local = crate::ledger::types::ChainHead {
            latest_entry_hash: b_hash,
            genesis: genesis.clone(),
            length: 2,
            head_signature: head_sig,
            head_public_key: head_pub,
            updated_at: "2026-01-01T00:00:01Z".into(),
        };
        let (payload, _) = build_verify_signatures_json(
            &[a, b],
            Some(&local),
            true,
            true,
            Some(export_path.as_path()),
            false,
            false,
            &[],
            1,
            false,
        )
        .unwrap();
        assert!(payload.ok);
        assert_eq!(payload.exit_code, sig_exit::OK);
        assert_eq!(
            payload.checkpoint.as_ref().map(|item| item.result),
            Some(crate::ledger::chain_checkpoint::CheckpointResultKind::Extends)
        );
        assert!(payload.signatures.trust.pin_empty);
        assert_eq!(payload.assurance.checkpoint, AssuranceState::Pass);
        assert_eq!(payload.assurance.status, AssuranceState::Unpinned);
        assert_eq!(payload.assurance.trust, AssuranceState::Unpinned);
        assert_eq!(payload.assurance.chain, AssuranceState::Pass);
    }

    #[test]
    fn signature_assurance_adoption_accepted_is_not_established() {
        let mut clean = bare_assurance_payload(true);
        clean.signatures.checked = true;
        clean.signatures.trust.pin_empty = false;
        clean.chain.checked = true;
        clean.chain.head = Some(VerifyChainHeadJson {
            signature_valid: true,
            hash_match: true,
            length_match: true,
        });
        clean.adoption = Some(VerifyAdoptionJson {
            accepted: true,
            adopted_count: 1,
            unresolved_count: 0,
            historical_continuity: "notEstablished".to_string(),
            manifest_digest: "abc".into(),
        });
        let assured = signature_assurance(&clean);
        assert_eq!(assured.status, AssuranceState::NotEstablished);
        assert_eq!(assured.chain, AssuranceState::NotEstablished);
        assert_eq!(
            clean
                .adoption
                .as_ref()
                .map(|item| item.historical_continuity.as_str()),
            Some("notEstablished")
        );

        let mut broken = clean;
        broken.ok = false;
        broken.exit_code = sig_exit::INVALID_OR_CHAIN;
        broken.chain.break_count = 1;
        let failed = signature_assurance(&broken);
        assert_eq!(failed.status, AssuranceState::Fail);
        assert_eq!(failed.chain, AssuranceState::Fail);
        assert_eq!(
            broken
                .adoption
                .as_ref()
                .map(|item| item.historical_continuity.as_str()),
            Some("notEstablished")
        );
    }

    #[test]
    fn signature_assurance_all_absent_is_not_requested() {
        let payload = bare_assurance_payload(true);
        let assured = signature_assurance(&payload);
        assert_eq!(assured.status, AssuranceState::NotRequested);
        assert_eq!(assured.validity, AssuranceState::NotRequested);
        assert_eq!(assured.trust, AssuranceState::NotRequested);
        assert_eq!(assured.chain, AssuranceState::NotRequested);
        assert_eq!(assured.checkpoint, AssuranceState::NotRequested);
    }

    #[test]
    fn signature_assurance_trust_pass_does_not_mean_valid() {
        let mut payload = bare_assurance_payload(false);
        payload.signatures.checked = true;
        payload.signatures.invalid = 1;
        payload.signatures.trust.pin_empty = false;
        payload.signatures.trust.unknown_key = 0;
        let assured = signature_assurance(&payload);
        assert_eq!(assured.validity, AssuranceState::Fail);
        assert_eq!(assured.trust, AssuranceState::Pass);
        assert_eq!(assured.status, AssuranceState::Fail);
        assert_eq!(assured.chain, AssuranceState::NotRequested);
        assert_eq!(assured.checkpoint, AssuranceState::NotRequested);
    }

    #[test]
    fn signature_assurance_is_stable() {
        let payload = bare_assurance_payload(true);
        assert_eq!(signature_assurance(&payload), signature_assurance(&payload));
    }

    #[test]
    fn signature_assurance_json_tokens() {
        let row = signed_unknown_entry();
        let (payload, _) = build_verify_signatures_json(
            &[row],
            None,
            true,
            false,
            None,
            false,
            false,
            &[],
            2,
            false,
        )
        .unwrap();
        let value: serde_json::Value =
            serde_json::from_str(&payload.to_json_string().unwrap()).unwrap();
        assert_eq!(value["assurance"]["status"], "unpinned");
        assert_eq!(value["assurance"]["chain"], "notRequested");
        let tokens = [
            (AssuranceState::Pass, "pass"),
            (AssuranceState::Fail, "fail"),
            (AssuranceState::NotRequested, "notRequested"),
            (AssuranceState::NotEstablished, "notEstablished"),
            (AssuranceState::Unpinned, "unpinned"),
            (AssuranceState::UnknownSigner, "unknownSigner"),
        ];
        for (state, token) in tokens {
            assert_eq!(serde_json::to_value(state).unwrap(), token);
        }
    }

    #[test]
    fn signature_assurance_missing_key_is_not_requested() {
        let row = signed_unknown_entry();
        let (payload, _) = build_verify_signatures_json(
            &[row],
            None,
            true,
            false,
            None,
            false,
            false,
            &[],
            2,
            false,
        )
        .unwrap();
        let mut value = serde_json::to_value(&payload).unwrap();
        value.as_object_mut().unwrap().remove("assurance");
        let back: VerifySignaturesJson = serde_json::from_value(value).unwrap();
        assert_eq!(back.ok, payload.ok);
        assert_eq!(back.assurance.status, AssuranceState::NotRequested);
        assert_eq!(back.assurance.validity, AssuranceState::NotRequested);
        assert_eq!(back.assurance.trust, AssuranceState::NotRequested);
        assert_eq!(back.assurance.chain, AssuranceState::NotRequested);
        assert_eq!(back.assurance.checkpoint, AssuranceState::NotRequested);
    }
}
