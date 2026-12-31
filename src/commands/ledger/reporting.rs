use crate::commands::helpers::{get_layout, load_ledger_config};
use crate::commands::hook_sidecar::{
    CODE_HEAD_UNCOVERED, CODE_PROMOTE_ORPHAN, PendingHookTx, RECOVER_HINT, head_message_hash,
    read_pending_sidecar,
};
use crate::ledger::*;
use crate::state::StateError;
use crate::state::damaged_database::{Look, damaged_database_help, unreadable_ledger_table};
use crate::state::storage::StorageManager;
use crate::util::clock::{Clock, SystemClock};
use chrono::{DateTime, Utc};
use miette::{IntoDiagnostic, Result};
use owo_colors::{OwoColorize, Stream, Style};
use serde::Serialize;

/// Lifecycle integrity signals for status / exit-code.
#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LifecycleSignals {
    pub promote_orphan: bool,
    pub head_uncovered: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub promote_orphan_tx_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub promote_error: Option<String>,
}

/// Stable schema version for `ledger status --json` (track 0093).
const STATUS_JSON_SCHEMA_VERSION: u32 = 1;

/// One committed ledger row on `ledger status --all --json` (0413).
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct HistoryRow {
    pub tx_id: String,
    pub committed_at: String,
    pub category: Category,
    pub entity: String,
    pub change_type: ChangeType,
    pub summary: String,
}

/// Wire payload for `ledger status --json` (v1).
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct StatusJson {
    pub schema_version: u32,
    pub work_root: String,
    pub state_dir: String,
    pub pending_count: usize,
    pub unaudited_count: usize,
    pub pending_tx_ids: Vec<String>,
    pub unaudited_file_count: usize,
    pub promote_orphan: bool,
    pub head_uncovered: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub promote_orphan_tx_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub promote_error: Option<String>,
    /// Present only for `ledger status --all --json`, including an empty vec.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub history: Option<Vec<HistoryRow>>,
    /// `history.len()` when `history` is present, including zero.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub history_count: Option<usize>,
}

/// Build the status JSON payload with lexicographically sorted `pendingTxIds`
/// (determinism; 0093 DoD-8). Shared by the live path and unit tests.
///
/// `work_root` / `state_dir` are the same absolute strings doctor
/// `environment` uses (`layout.root` / `layout.state_dir`). Always present.
pub fn build_status_json(
    mut pending_tx_ids: Vec<String>,
    unaudited_count: usize,
    unaudited_file_count: usize,
    signals: &LifecycleSignals,
    work_root: &str,
    state_dir: &str,
    mut history: Option<Vec<HistoryRow>>,
) -> StatusJson {
    pending_tx_ids.sort();
    if let Some(rows) = history.as_mut() {
        rows.sort_by(|left, right| {
            left.committed_at
                .cmp(&right.committed_at)
                .then_with(|| left.tx_id.cmp(&right.tx_id))
        });
    }
    let history_count = history.as_ref().map(Vec::len);
    StatusJson {
        schema_version: STATUS_JSON_SCHEMA_VERSION,
        work_root: work_root.to_string(),
        state_dir: state_dir.to_string(),
        pending_count: pending_tx_ids.len(),
        unaudited_count,
        pending_tx_ids,
        unaudited_file_count,
        promote_orphan: signals.promote_orphan,
        head_uncovered: signals.head_uncovered,
        promote_orphan_tx_id: signals.promote_orphan_tx_id.clone(),
        promote_error: signals.promote_error.clone(),
        history,
        history_count,
    }
}

fn history_row_from_entry(entry: LedgerEntry) -> HistoryRow {
    HistoryRow {
        tx_id: entry.tx_id,
        committed_at: entry.committed_at,
        category: entry.category,
        entity: entry.entity_normalized,
        change_type: entry.change_type,
        summary: entry.summary,
    }
}

fn clip_history_cell(
    value: &str,
    max_chars: usize,
    style: crate::output::table::TableStyleKind,
) -> String {
    crate::output::table::truncate_chars(value, max_chars, style)
}

/// Inspect the pending_hook_tx sidecar for promote-fail / HEAD-match coverage gaps.
///
/// **Honest minimum:** `head_uncovered` is co-set with orphan/sidecar detection
/// only. There is no independent scan of COMMITTED/SKIPPED rows against HEAD
/// when the sidecar is absent. See `docs/lifecycle-integrity.md`.
pub fn detect_lifecycle_signals(layout: &crate::state::layout::Layout) -> LifecycleSignals {
    let mut signals = LifecycleSignals::default();
    let sidecar_path = layout.state_subdir().join("pending_hook_tx");
    let Ok(Some(pending)) = read_pending_sidecar(sidecar_path.as_std_path()) else {
        return signals;
    };

    let head_hash = head_message_hash(layout.root.as_std_path());
    let matches_head = head_hash
        .as_deref()
        .is_some_and(|h| h == pending.commit_msg_hash);

    if pending.is_promote_failed() {
        signals.promote_orphan = true;
        signals.promote_orphan_tx_id = Some(pending.tx_id.clone());
        signals.promote_error = pending.promote_error.clone();
        // Promote-failed orphans also mean HEAD is not covered by a COMMITTED row.
        signals.head_uncovered = true;
    } else if matches_head {
        // HEAD-matching pending without successful promote → uncovered trail.
        signals.promote_orphan = true;
        signals.head_uncovered = true;
        signals.promote_orphan_tx_id = Some(pending.tx_id.clone());
    }

    signals
}

fn would_block(pending_count: usize, unaudited_count: usize, signals: &LifecycleSignals) -> bool {
    pending_count > 0 || unaudited_count > 0 || signals.promote_orphan || signals.head_uncovered
}

/// Apply --exit-code policy per phase0 observe matrix.
///
/// - enforce: exit 1 on would-block
/// - observe default: exit 0 + banner WARN
/// - observe + strict_observe_signal (or LEDGERFUL_STRICT_OBSERVE_SIGNAL=1): exit 2
fn apply_exit_code(
    config: &crate::config::model::Config,
    exit_code: bool,
    strict_observe_signal: bool,
    pending_count: usize,
    unaudited_count: usize,
    signals: &LifecycleSignals,
) {
    if !exit_code || !would_block(pending_count, unaudited_count, signals) {
        return;
    }

    let strict_env = std::env::var("LEDGERFUL_STRICT_OBSERVE_SIGNAL")
        .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
        .unwrap_or(false);
    let strict = strict_observe_signal || strict_env;

    if config.gate.is_enforce() {
        std::process::exit(blocked_exit_code(
            pending_count,
            unaudited_count,
            run_by_ledger_gate(),
        ));
    }

    // Single emission via cli_summary (0093 DoD-9). Level-split writer routes
    // warn! → stderr so `ledger status --json` keeps stdout JSON-only.
    let only_open =
        unaudited_count == 0 && !signals.promote_orphan && !signals.head_uncovered && !strict;
    let remediation = if signals.promote_orphan {
        RECOVER_HINT
    } else if only_open {
        open_transactions_hint(pending_count, config.intent.required != "never")
    } else {
        "Set gate to enforce for blocking exit codes, or pass --strict-observe-signal for exit 2."
    };
    tracing::warn!(
        target: "cli_summary",
        "[Ledgerful] WARNING: observe mode would-block (pending={}, unaudited={}, promote_orphan={}, head_uncovered={}). {}",
        pending_count,
        unaudited_count,
        signals.promote_orphan,
        signals.head_uncovered,
        remediation
    );
    if strict {
        // The ledger gate hook reads one code for work that blocks.
        std::process::exit(if run_by_ledger_gate() {
            blocked_exit_code(pending_count, unaudited_count, true)
        } else {
            2
        });
    }
}

/// The end of the observe warning when open transactions are its only reason.
/// The commit hook links one open transaction to the next commit, whatever that
/// commit holds, and of several only the one of the same entity. With
/// `intent.required = "never"` it does nothing.
fn open_transactions_hint(pending_count: usize, hooks_record: bool) -> &'static str {
    match (pending_count, hooks_record) {
        (1, true) => {
            "This warning blocks nothing. With the Ledgerful commit hooks, your next commit records the open transaction. To close it without a commit, run `ledgerful ledger commit <tx-id> --summary '...' --reason '...'`."
        }
        (1, false) => {
            "This warning blocks nothing. Close the open transaction with `ledgerful ledger commit <tx-id> --summary '...' --reason '...'`."
        }
        (_, false) => {
            "This warning blocks nothing. Close each open transaction with `ledgerful ledger commit <tx-id> --summary '...' --reason '...'`."
        }
        (_, true) => {
            "This warning blocks nothing. With the Ledgerful commit hooks, your next commit records the open transaction of the same file or folder, if there is one. The others stay open until you run `ledgerful ledger commit <tx-id> --summary '...' --reason '...'`."
        }
    }
}

/// Named options for [`execute_ledger_status`].
///
/// `LedgerCommands::Status.global` stays on the clap enum and is handled in
/// dispatch (`execute_ledger_status_global`); it is not part of this execute
/// signature.
pub struct LedgerStatusOpts {
    pub entity_filter: Option<String>,
    pub compact: bool,
    pub exit_code: bool,
    pub verify_signatures: bool,
    pub json: bool,
    pub all: bool,
    pub strict_observe_signal: bool,
}

/// The ledger gate hook sets this on the check it runs (0874). The hook names
/// the steps for open transactions and drift on exit 1 only, so under it a check
/// that fails for another reason ends with `GATE_OTHER_REASON_EXIT`. A release
/// that does not read it ends with 1 for every reason.
const LEDGER_GATE_ENV: &str = "LEDGERFUL_LEDGER_GATE";
const GATE_OTHER_REASON_EXIT: i32 = 3;

fn run_by_ledger_gate() -> bool {
    std::env::var_os(LEDGER_GATE_ENV).is_some_and(|value| !value.is_empty())
}

/// The exit code of a would-block in enforce mode.
fn blocked_exit_code(pending_count: usize, unaudited_count: usize, by_gate: bool) -> i32 {
    if by_gate && pending_count == 0 && unaudited_count == 0 {
        GATE_OTHER_REASON_EXIT
    } else {
        1
    }
}

/// The advice of `doctor` for a ledger table that is missing or cannot be read
/// (0874). A database of another schema version keeps its own message: an older
/// one does not open here, and a newer one opens but is left out.
fn unreadable_table_advice() -> Option<String> {
    let layout = get_layout().ok()?;
    let storage = StorageManager::open_read_only_sqlite_only(&layout).ok()?;
    let version: i64 = storage
        .get_connection()
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .ok()?;
    if usize::try_from(version).ok()? != crate::state::migrations::get_migrations_count() {
        return None;
    }
    unreadable_ledger_table(
        storage.get_connection(),
        layout.state_subdir().as_std_path(),
        Look::Whole,
    )
    .map(|(_, advice)| advice)
}

pub fn execute_ledger_status(opts: LedgerStatusOpts) -> Result<()> {
    let gate = opts.exit_code;
    let result = ledger_status(opts);
    let Err(error) = result else {
        return Ok(());
    };
    let advice = unreadable_table_advice();
    if gate {
        // The hooks print advice on pending work and drift after exit 1; it does
        // not fit a check that could not be made.
        if run_by_ledger_gate() {
            crate::output::requested_exit::replace_exit(GATE_OTHER_REASON_EXIT);
        }
        // A database that this release cannot read (0849) or that is damaged
        // (0851, 0874): an older hook prints its advice whatever the reason.
        if matches!(
            error.downcast_ref::<StateError>(),
            Some(StateError::SchemaTooNew { .. })
        ) || advice.is_some()
            || damaged_database_help(&error).is_some()
        {
            eprintln!(
                "[Ledgerful] The project data could not be read, so pending transactions and drift were not checked."
            );
        }
    }
    match advice {
        Some(advice) => Err(miette::miette!(help = advice, "{error}")),
        None => Err(error),
    }
}

fn ledger_status(opts: LedgerStatusOpts) -> Result<()> {
    let LedgerStatusOpts {
        entity_filter,
        compact,
        exit_code,
        verify_signatures,
        json,
        all,
        strict_observe_signal,
    } = opts;
    let layout = get_layout()?;

    if verify_signatures {
        crate::commands::verify::verify_ledger_signatures(&layout)?;
    }

    let mut storage = StorageManager::open_read_only_sqlite_only(&layout)?;
    let config = load_ledger_config(&layout)?;
    let stale_threshold = config.ledger.stale_threshold_hours as i64;
    let tx_mgr = TransactionManager::new(&mut storage, layout.root.clone().into(), config.clone());
    let clock = SystemClock;
    let signals = detect_lifecycle_signals(&layout);

    if config.gate.is_observe() && !compact && !json {
        println!(
            "{} {}",
            "Notice:".if_supports_color(Stream::Stdout, |s| s.style(Style::new().bold().yellow())),
            "Gate mode is observe — block conditions will warn, not block."
                .if_supports_color(Stream::Stdout, |s| s.yellow())
        );
    }

    // `--json` wins over `--compact` when both are set.
    if json {
        return status_json(
            &tx_mgr,
            &layout,
            &config,
            &signals,
            exit_code,
            strict_observe_signal,
            all,
        );
    }

    if let Some(entity) = entity_filter {
        return status_entity(&tx_mgr, &clock, stale_threshold, &entity, all);
    }

    let pending = tx_mgr
        .get_all_pending()
        .map_err(|e| miette::miette!("{}", e))?;
    let unaudited = tx_mgr
        .get_all_unaudited()
        .map_err(|e| miette::miette!("{}", e))?;
    if compact {
        return status_compact(
            &layout,
            &config,
            &signals,
            &pending,
            &unaudited,
            exit_code,
            strict_observe_signal,
        );
    }

    status_git_human(
        &layout,
        &config,
        &signals,
        &clock,
        stale_threshold,
        pending,
        unaudited,
        all,
        exit_code,
        strict_observe_signal,
        &tx_mgr,
    )
}

fn status_json(
    tx_mgr: &TransactionManager<'_>,
    layout: &crate::state::layout::Layout,
    config: &crate::config::model::Config,
    signals: &LifecycleSignals,
    exit_code: bool,
    strict_observe_signal: bool,
    all: bool,
) -> Result<()> {
    let pending = tx_mgr
        .get_all_pending()
        .map_err(|e| miette::miette!("{}", e))?;
    let unaudited = tx_mgr
        .get_all_unaudited()
        .map_err(|e| miette::miette!("{}", e))?;
    let pending_tx_ids: Vec<String> = pending.iter().map(|t| t.tx_id.clone()).collect();
    let unaudited_file_count = unaudited.iter().map(|u| u.drift_count as usize).sum();
    let history = if all {
        let db = LedgerDb::new(tx_mgr.get_connection());
        let entries = db
            .get_all_committed_ledger_entries()
            .map_err(|e| miette::miette!("{}", e))?;
        Some(
            entries
                .into_iter()
                .map(history_row_from_entry)
                .collect::<Vec<_>>(),
        )
    } else {
        None
    };
    let status = build_status_json(
        pending_tx_ids,
        unaudited.len(),
        unaudited_file_count,
        signals,
        layout.root.as_str(),
        layout.state_dir.as_str(),
        history,
    );

    println!(
        "{}",
        serde_json::to_string_pretty(&status).into_diagnostic()?
    );

    apply_exit_code(
        config,
        exit_code,
        strict_observe_signal,
        status.pending_count,
        status.unaudited_count,
        signals,
    );
    Ok(())
}

fn status_entity(
    tx_mgr: &TransactionManager<'_>,
    clock: &SystemClock,
    stale_threshold: i64,
    entity: &str,
    all: bool,
) -> Result<()> {
    println!(
        "Ledger Status for {}:",
        entity.if_supports_color(Stream::Stdout, |s| s.cyan())
    );
    if let Some(pending) = tx_mgr
        .get_pending(entity)
        .map_err(|e| miette::miette!("{}", e))?
    {
        let started_at = DateTime::parse_from_rfc3339(&pending.started_at).into_diagnostic()?;
        let age_str = clock.relative_time(started_at.with_timezone(&Utc));

        let status_icon = if Utc::now()
            .signed_duration_since(started_at.with_timezone(&Utc))
            .num_hours()
            >= stale_threshold
        {
            get_status_icon(LedgerStatus::Stale)
        } else {
            get_status_icon(LedgerStatus::Pending)
        };

        println!(
            "  {} PENDING: {} [{}] {}",
            status_icon,
            pending
                .tx_id
                .if_supports_color(Stream::Stdout, |s| s.yellow()),
            crate::ledger::ui::with_icon(
                &get_category_icon(&pending.category),
                format!("{:?}", pending.category),
            ),
            age_str.if_supports_color(Stream::Stdout, |s| s.dimmed())
        );
    } else {
        println!("  No pending transaction.");
    }

    println!("\nRecent History:");
    let entries = tx_mgr
        .get_ledger_entries(entity)
        .map_err(|e| miette::miette!("{}", e))?;

    if entries.is_empty() {
        println!("  No history found.");
    } else {
        let mut table = crate::output::table::build_table(vec!["Time", "Icon", "Type", "Summary"]);
        let limit = if all { usize::MAX } else { 10 };
        for entry in entries.iter().take(limit) {
            let committed_at =
                DateTime::parse_from_rfc3339(&entry.committed_at).into_diagnostic()?;
            table.add_row(vec![
                clock
                    .relative_time(committed_at.with_timezone(&Utc))
                    .if_supports_color(Stream::Stdout, |s| s.dimmed())
                    .to_string(),
                get_change_type_icon(&entry.change_type),
                format!("{:?}", entry.change_type)
                    .if_supports_color(Stream::Stdout, |s| s.blue())
                    .to_string(),
                entry.summary.clone(),
            ]);
        }
        println!("{}", table);
    }
    Ok(())
}

/// Frozen compact grammar (0200): `Ledger [<workRoot>]: N pending, M unaudited drift.`
/// plus optional ` CRITICAL [PROMOTE_ORPHAN]` / ` CRITICAL [HEAD_UNCOVERED]`.
/// Recover hint is stderr-only and is not part of the stdout line.
fn format_compact_status(
    work_root: &str,
    pending_count: usize,
    unaudited_count: usize,
    signals: &LifecycleSignals,
) -> (String, Option<&'static str>) {
    let mut line = format!(
        "Ledger [{}]: {} pending, {} unaudited drift.",
        work_root,
        pending_count
            .to_string()
            .if_supports_color(Stream::Stdout, |s| s.yellow()),
        unaudited_count
            .to_string()
            .if_supports_color(Stream::Stdout, |s| s.red())
    );
    if signals.promote_orphan {
        line.push_str(&format!(
            " {}[{}]",
            "CRITICAL ".if_supports_color(Stream::Stdout, |s| s.style(Style::new().red().bold())),
            CODE_PROMOTE_ORPHAN.if_supports_color(Stream::Stdout, |s| s.red())
        ));
    }
    if signals.head_uncovered {
        line.push_str(&format!(
            " {}[{}]",
            "CRITICAL ".if_supports_color(Stream::Stdout, |s| s.style(Style::new().red().bold())),
            CODE_HEAD_UNCOVERED.if_supports_color(Stream::Stdout, |s| s.red())
        ));
    }
    let recover = signals.promote_orphan.then_some(RECOVER_HINT);
    (line, recover)
}

fn status_compact(
    layout: &crate::state::layout::Layout,
    config: &crate::config::model::Config,
    signals: &LifecycleSignals,
    pending: &[Transaction],
    unaudited: &[Transaction],
    exit_code: bool,
    strict_observe_signal: bool,
) -> Result<()> {
    let pending_count = pending.len();
    let unaudited_count = unaudited.len();
    let (line, recover) = format_compact_status(
        layout.root.as_str(),
        pending_count,
        unaudited_count,
        signals,
    );
    println!("{line}");
    if let Some(hint) = recover {
        eprintln!("  Recover with: {hint}");
    }
    if exit_code {
        // The recovery hint above settles the transaction of a stopped promotion.
        let orphan = signals.promote_orphan_tx_id.as_deref();
        for blocker in blocker_lines(pending, unaudited, orphan) {
            eprintln!("{blocker}");
        }
    }
    apply_exit_code(
        config,
        exit_code,
        strict_observe_signal,
        pending_count,
        unaudited_count,
        signals,
    );
    Ok(())
}

/// How many pending transactions and drifted files the gate names.
const BLOCKERS_SHOWN: usize = 3;

/// What blocks the gate and how to settle it, oldest pending transaction first,
/// without the transaction `orphan`.
fn blocker_lines(
    pending: &[Transaction],
    unaudited: &[Transaction],
    orphan: Option<&str>,
) -> Vec<String> {
    let pending: Vec<&Transaction> = pending
        .iter()
        .filter(|tx| orphan != Some(tx.tx_id.as_str()))
        .collect();
    let mut lines = Vec::new();
    // `get_all_pending` lists the newest first.
    for tx in pending.iter().rev().take(BLOCKERS_SHOWN) {
        lines.push(format!(
            "[Ledgerful] Pending: {}",
            escape_control_chars(&tx.entity)
        ));
        lines.push(format!(
            "[Ledgerful]   ledgerful ledger commit {} --summary \"...\" --reason \"...\"",
            tx.tx_id
        ));
    }
    if pending.len() > BLOCKERS_SHOWN {
        lines.push(format!(
            "[Ledgerful] and {} more pending. See all: ledgerful ledger status",
            pending.len() - BLOCKERS_SHOWN
        ));
    }
    for tx in unaudited.iter().take(BLOCKERS_SHOWN) {
        lines.push(format!(
            "[Ledgerful] Unaudited drift: {}",
            escape_control_chars(&tx.entity)
        ));
    }
    if unaudited.len() > BLOCKERS_SHOWN {
        lines.push(format!(
            "[Ledgerful] and {} more drifted. See all: ledgerful ledger status",
            unaudited.len() - BLOCKERS_SHOWN
        ));
    }
    if !unaudited.is_empty() {
        lines.push(
            "[Ledgerful] Settle all drift: ledgerful ledger reconcile --all --reason \"...\""
                .to_string(),
        );
    }
    lines
}

/// A control character prints escaped, so a name cannot forge a line.
fn escape_control_chars(text: &str) -> String {
    text.chars()
        .map(|ch| {
            if ch.is_control() {
                ch.escape_default().to_string()
            } else {
                ch.to_string()
            }
        })
        .collect()
}

#[allow(clippy::too_many_arguments)]
fn status_git_human(
    layout: &crate::state::layout::Layout,
    config: &crate::config::model::Config,
    signals: &LifecycleSignals,
    clock: &SystemClock,
    stale_threshold: i64,
    pending: Vec<Transaction>,
    unaudited: Vec<Transaction>,
    all: bool,
    exit_code: bool,
    strict_observe_signal: bool,
    tx_mgr: &TransactionManager<'_>,
) -> Result<()> {
    let pending_count = pending.len();
    let unaudited_count = unaudited.len();

    println!(
        "{}",
        "Ledgerful Ledger Status"
            .if_supports_color(Stream::Stdout, |s| s.style(Style::new().bold().underline()))
    );
    println!(
        "Work root: {}",
        layout
            .root
            .as_str()
            .if_supports_color(Stream::Stdout, |s| s.cyan())
    );

    print_impact_freshness(layout, config);

    if signals.promote_orphan || signals.head_uncovered {
        println!(
            "\n{} {}",
            "CRITICAL".if_supports_color(Stream::Stdout, |s| s.style(Style::new().red().bold())),
            "LIFECYCLE INTEGRITY"
                .if_supports_color(Stream::Stdout, |s| s.style(Style::new().red().bold()))
        );
        if signals.promote_orphan {
            println!(
                "  [{}] Promote orphan retained (tx={}). Recover with: {}",
                CODE_PROMOTE_ORPHAN.if_supports_color(Stream::Stdout, |s| s.red()),
                signals.promote_orphan_tx_id.as_deref().unwrap_or("unknown"),
                RECOVER_HINT
            );
            if let Some(ref err) = signals.promote_error {
                println!("    promote_error: {err}");
            }
        }
        if signals.head_uncovered {
            println!(
                "  [{}] HEAD uncovered via promote-fail/HEAD-matching pending sidecar (message-hash heuristic; not a full material-HEAD-without-row scan).",
                CODE_HEAD_UNCOVERED.if_supports_color(Stream::Stdout, |s| s.red())
            );
        }
    }

    println!(
        "\n{} {}",
        get_status_icon(LedgerStatus::Pending),
        "PENDING TRANSACTIONS"
            .if_supports_color(Stream::Stdout, |s| s.style(Style::new().yellow().bold()))
    );

    print_pending_sidecar(layout);

    if pending.is_empty() {
        println!("  None.");
    } else {
        let mut table = crate::output::table::build_table(vec!["ID", "Category", "Entity", "Age"]);
        for tx in pending {
            let started_at = DateTime::parse_from_rfc3339(&tx.started_at).into_diagnostic()?;
            let age_str = clock.relative_time(started_at.with_timezone(&Utc));
            let is_stale = Utc::now()
                .signed_duration_since(started_at.with_timezone(&Utc))
                .num_hours()
                >= stale_threshold;
            let stale_indicator = if is_stale {
                format!("{} STALE", get_status_icon(LedgerStatus::Stale))
            } else {
                "".to_string()
            };

            table.add_row(vec![
                tx.tx_id
                    .if_supports_color(Stream::Stdout, |s| s.yellow())
                    .to_string(),
                crate::ledger::ui::with_icon(
                    &get_category_icon(&tx.category),
                    format!("{:?}", tx.category),
                ),
                tx.entity
                    .if_supports_color(Stream::Stdout, |s| s.cyan())
                    .to_string(),
                format!(
                    "{} {}",
                    age_str.if_supports_color(Stream::Stdout, |s| s.dimmed()),
                    stale_indicator
                ),
            ]);
        }
        println!("{}", table);
    }

    println!(
        "\n{} {}",
        get_status_icon(LedgerStatus::Stale),
        "UNAUDITED DRIFT".if_supports_color(Stream::Stdout, |s| s.style(Style::new().red().bold()))
    );
    if unaudited.is_empty() {
        println!("  None.");
    } else {
        let mut table = crate::output::table::build_table(vec!["Entity", "Changes", "Last Seen"]);
        for tx in unaudited {
            let last_seen = if let Some(ts) = tx.last_seen_at {
                if let Ok(dt) = DateTime::parse_from_rfc3339(&ts) {
                    clock.relative_time(dt.with_timezone(&Utc))
                } else {
                    ts
                }
            } else {
                "unknown".to_string()
            };

            table.add_row(vec![
                tx.entity
                    .if_supports_color(Stream::Stdout, |s| s.cyan())
                    .to_string(),
                tx.drift_count
                    .to_string()
                    .if_supports_color(Stream::Stdout, |s| s.bold())
                    .to_string(),
                last_seen
                    .if_supports_color(Stream::Stdout, |s| s.dimmed())
                    .to_string(),
            ]);
        }
        println!("{}", table);
    }

    if all {
        println!(
            "\n{} {}",
            get_status_icon(LedgerStatus::Committed),
            "RECENT HISTORY"
                .if_supports_color(Stream::Stdout, |s| s.style(Style::new().blue().bold()))
        );
        let db = LedgerDb::new(tx_mgr.get_connection());
        let entries = db
            .get_all_committed_ledger_entries()
            .map_err(|e| miette::miette!("{}", e))?;

        if entries.is_empty() {
            println!("  No history found.");
        } else {
            let style = crate::output::table::resolve_table_style();
            let mut table =
                crate::output::table::build_table(vec!["Time", "Entity", "Type", "Summary"]);
            for entry in entries {
                let committed_at =
                    DateTime::parse_from_rfc3339(&entry.committed_at).into_diagnostic()?;
                table.add_row(vec![
                    clock
                        .relative_time(committed_at.with_timezone(&Utc))
                        .if_supports_color(Stream::Stdout, |s| s.dimmed())
                        .to_string(),
                    clip_history_cell(&entry.entity_normalized, 48, style)
                        .if_supports_color(Stream::Stdout, |s| s.cyan())
                        .to_string(),
                    format!("{:?}", entry.change_type)
                        .if_supports_color(Stream::Stdout, |s| s.blue())
                        .to_string(),
                    clip_history_cell(&entry.summary, 80, style),
                ]);
            }
            println!("{}", table);
        }
    }

    apply_exit_code(
        config,
        exit_code,
        strict_observe_signal,
        pending_count,
        unaudited_count,
        signals,
    );
    Ok(())
}

fn print_impact_freshness(
    layout: &crate::state::layout::Layout,
    config: &crate::config::model::Config,
) {
    if let Ok(repo) = crate::git::repo::open_repo(layout.root.as_std_path())
        && let Ok((head_hash, branch_name)) = crate::git::repo::get_head_info(&repo)
    {
        let changes = crate::git::status::get_repo_status(&repo).unwrap_or_default();
        let filtered = crate::git::ignore::filter_ignored_changes(
            changes,
            &config.watch.ignore_patterns,
            true,
        )
        .unwrap_or_default();
        let snapshot = crate::git::RepoSnapshot {
            head_hash,
            branch_name,
            is_clean: filtered.is_empty(),
            changes: filtered,
        };
        let freshness = crate::state::reports::check_impact_freshness(layout, &snapshot);
        let freshness_str = match freshness {
            crate::state::reports::ImpactFreshness::Missing => "None"
                .if_supports_color(Stream::Stdout, |s| s.yellow())
                .to_string(),
            crate::state::reports::ImpactFreshness::CurrentClean => "Current (Clean)"
                .if_supports_color(Stream::Stdout, |s| s.green())
                .to_string(),
            crate::state::reports::ImpactFreshness::CurrentDirty => "Current (Dirty)"
                .if_supports_color(Stream::Stdout, |s| s.green())
                .to_string(),
            crate::state::reports::ImpactFreshness::Stale { reason } => {
                format!("STALE ({}) — run 'ledgerful impact' to refresh", reason)
                    .if_supports_color(Stream::Stdout, |s| s.red())
                    .to_string()
            }
            crate::state::reports::ImpactFreshness::Corrupt { .. } => "Corrupt"
                .if_supports_color(Stream::Stdout, |s| s.red())
                .to_string(),
        };
        println!("Impact Report: {}", freshness_str);
    }
}

fn print_pending_sidecar(layout: &crate::state::layout::Layout) {
    let sidecar_path = layout.state_subdir().join("pending_hook_tx");
    if !sidecar_path.exists() {
        return;
    }
    match std::fs::read_to_string(&sidecar_path) {
        Ok(content) => match serde_json::from_str::<PendingHookTx>(&content) {
            Ok(pending_sidecar) => {
                let mut matches_head = false;
                if let Some(current_hash) = head_message_hash(layout.root.as_std_path()) {
                    matches_head = current_hash == pending_sidecar.commit_msg_hash;
                }
                if pending_sidecar.is_promote_failed() {
                    println!(
                        "  {} [Sidecar] PROMOTE_FAILED orphan (tx {}) — do not GC; {}",
                        get_status_icon(LedgerStatus::Stale),
                        pending_sidecar.tx_id,
                        RECOVER_HINT
                    );
                } else if matches_head {
                    println!(
                        "  {} [Sidecar] Pending commit sidecar message hash matches HEAD",
                        get_status_icon(LedgerStatus::Pending)
                    );
                } else {
                    let mut matches_editmsg = false;
                    let editmsg_path = layout
                        .root
                        .as_std_path()
                        .join(".git")
                        .join("COMMIT_EDITMSG");
                    let index_lock_path = layout.root.as_std_path().join(".git").join("index.lock");

                    if editmsg_path.exists()
                        && index_lock_path.exists()
                        && let Ok(edit_msg) = std::fs::read_to_string(&editmsg_path)
                    {
                        let edit_hash = crate::commands::hook_sidecar::message_hash(
                            layout.root.as_std_path(),
                            &edit_msg,
                        );
                        matches_editmsg = edit_hash == pending_sidecar.commit_msg_hash;
                    }

                    if matches_editmsg {
                        println!(
                            "  {} [Sidecar] Pending commit sidecar matches active COMMIT_EDITMSG",
                            get_status_icon(LedgerStatus::Pending)
                        );
                    } else {
                        println!(
                            "  {} [Sidecar] Pending commit sidecar exists but does NOT match HEAD or active commit (stale)",
                            get_status_icon(LedgerStatus::Pending)
                        );
                    }
                }
            }
            Err(e) => {
                tracing::warn!("Failed to parse pending hook sidecar: {}", e);
                println!(
                    "  {} [Sidecar] Pending commit sidecar is broken/unparseable (stale)",
                    get_status_icon(LedgerStatus::Stale)
                );
            }
        },
        Err(e) => {
            tracing::warn!("Failed to read pending hook sidecar: {}", e);
            println!(
                "  {} [Sidecar] Pending commit sidecar is unreadable (stale)",
                get_status_icon(LedgerStatus::Stale)
            );
        }
    }
}

/// Export stable provenance as pretty-printed JSON.
///
/// When `output` is `None`, writes JSON to stdout. When `Some(path)`, writes
/// to the specified file path. `--limit` / `--offset` page via SQL COUNT +
/// LIMIT/OFFSET (`committed_at ASC, tx_id ASC`).
pub fn execute_ledger_export_provenance(
    output: Option<String>,
    limit: Option<usize>,
    offset: usize,
) -> Result<()> {
    if limit == Some(0) {
        miette::bail!("--limit must be at least 1");
    }
    let layout = get_layout()?;
    let storage = StorageManager::open_read_only(&layout)?;
    let db = LedgerDb::new(storage.get_connection());
    let (page, total) = db
        .get_committed_ledger_entries_page(limit, offset)
        .map_err(|e| miette::miette!("{}", e))?;

    if let Some(lim) = limit
        && offset.saturating_add(lim) < total
    {
        eprintln!("truncated: offset={offset} limit={lim} total={total}");
    }

    if let Some(output_path) = output {
        let file = std::fs::File::create(&output_path).into_diagnostic()?;
        serde_json::to_writer_pretty(file, &page).into_diagnostic()?;
        println!(
            "{} Stable provenance exported to {}",
            "SUCCESS:".if_supports_color(Stream::Stdout, |s| s.style(Style::new().green().bold())),
            output_path
        );
    } else {
        serde_json::to_writer_pretty(std::io::stdout(), &page).into_diagnostic()?;
    }
    Ok(())
}

/// Export a redacted, cryptographically verifiable public ledger bundle.
///
/// Delegates to `crate::ledger::public_export::export_public_bundle`, which
/// performs all allowlist filtering, pseudonymization, manifest generation,
/// and optional bot-key signing.
pub fn execute_ledger_export_public(options: crate::ledger::ExportOptions<'_>) -> Result<()> {
    crate::ledger::export_public_bundle(options)
}

#[cfg(test)]
mod status_json_tests {
    use super::*;

    #[test]
    fn pending_tx_ids_sorted_and_stable_via_real_builder() {
        // Exercises the production `build_status_json` / `StatusJson` path
        // (not a reimplemented fixture).
        let signals = LifecycleSignals::default();
        let a = build_status_json(
            vec!["z-tx".into(), "a-tx".into(), "m-tx".into()],
            0,
            0,
            &signals,
            "/repo",
            "/repo/.ledgerful",
            None,
        );
        let b = build_status_json(
            vec!["m-tx".into(), "z-tx".into(), "a-tx".into()],
            0,
            0,
            &signals,
            "/repo",
            "/repo/.ledgerful",
            None,
        );
        assert_eq!(a.pending_tx_ids, vec!["a-tx", "m-tx", "z-tx"]);
        assert_eq!(a.pending_count, 3);
        assert_eq!(a.schema_version, STATUS_JSON_SCHEMA_VERSION);
        assert_eq!(a.work_root, "/repo");
        assert_eq!(a.state_dir, "/repo/.ledgerful");
        assert_eq!(a, b);
        let ja = serde_json::to_string(&a).unwrap();
        let jb = serde_json::to_string(&b).unwrap();
        assert_eq!(ja, jb);
        let pretty = serde_json::to_string_pretty(&a).unwrap();
        assert!(pretty.contains("schemaVersion"));
        assert!(pretty.contains("pendingTxIds"));
        assert!(pretty.contains("workRoot"));
        assert!(pretty.contains("stateDir"));
        assert!(
            !pretty.contains("collisions"),
            "0223: StatusJson v1 must not grow collisions[] (0224 owns that array); got {pretty}"
        );
    }

    fn history_row(tx_id: &str, committed_at: &str, summary: &str) -> HistoryRow {
        HistoryRow {
            tx_id: tx_id.to_string(),
            committed_at: committed_at.to_string(),
            category: Category::Bugfix,
            entity: "src/impact/analysis/mod.rs".to_string(),
            change_type: ChangeType::Modify,
            summary: summary.to_string(),
        }
    }

    fn status_object(history: Option<Vec<HistoryRow>>) -> serde_json::Value {
        let status = build_status_json(
            Vec::new(),
            0,
            0,
            &LifecycleSignals::default(),
            "/repo",
            "/repo/.ledgerful",
            history,
        );
        serde_json::to_value(status).expect("status json")
    }

    #[test]
    fn status_json_without_all_omits_history_keys() {
        let value = status_object(None);
        let object = value.as_object().expect("object");
        assert!(!object.contains_key("history"));
        assert!(!object.contains_key("historyCount"));
        assert_eq!(value["schemaVersion"], 1);
    }

    #[test]
    fn status_json_all_empty_emits_empty_history() {
        let value = status_object(Some(Vec::new()));
        assert_eq!(value["history"], serde_json::json!([]));
        assert_eq!(value["historyCount"], 0);
        assert_eq!(value["schemaVersion"], 1);
    }

    #[test]
    fn status_json_all_sorts_by_committed_at_then_tx_id() {
        let value = status_object(Some(vec![
            history_row("m-tx", "2026-09-22T12:00:00Z", "later"),
            history_row("b-tx", "2026-09-22T11:00:00Z", "tie-b"),
            history_row("a-tx", "2026-09-22T11:00:00Z", "tie-a"),
        ]));
        let ids: Vec<&str> = value["history"]
            .as_array()
            .expect("history")
            .iter()
            .map(|row| row["txId"].as_str().expect("txId"))
            .collect();
        assert_eq!(ids, vec!["a-tx", "b-tx", "m-tx"]);
        assert_eq!(value["historyCount"], 3);
        let first = &value["history"][0];
        assert_eq!(first["entity"], "src/impact/analysis/mod.rs");
        assert_eq!(first["changeType"], "MODIFY");
        assert_eq!(first["category"], "BUGFIX");
        assert_eq!(first["summary"], "tie-a");
        assert_eq!(first["committedAt"], "2026-09-22T11:00:00Z");
    }

    #[test]
    fn status_json_all_keeps_full_summary() {
        let summary = "s".repeat(200);
        let value = status_object(Some(vec![history_row(
            "one",
            "2026-01-01T00:00:00Z",
            &summary,
        )]));
        assert_eq!(value["historyCount"], 1);
        assert_eq!(value["history"][0]["summary"], summary);
        assert_eq!(value["history"].as_array().expect("history").len(), 1);
    }

    #[test]
    fn clip_history_cell_uses_style_ellipsis_at_80_and_48() {
        let summary = "s".repeat(200);
        let entity = "e".repeat(90);
        let ascii_summary =
            clip_history_cell(&summary, 80, crate::output::table::TableStyleKind::Ascii);
        let utf8_summary =
            clip_history_cell(&summary, 80, crate::output::table::TableStyleKind::Utf8);
        let ascii_entity =
            clip_history_cell(&entity, 48, crate::output::table::TableStyleKind::Ascii);
        assert_eq!(ascii_summary, format!("{}...", "s".repeat(80)));
        assert_eq!(utf8_summary, format!("{}…", "s".repeat(80)));
        assert_eq!(ascii_entity, format!("{}...", "e".repeat(48)));
        assert_eq!(
            clip_history_cell("short", 80, crate::output::table::TableStyleKind::Ascii),
            "short"
        );
    }

    #[test]
    fn would_block_stream_stays_on_warn_cli_summary() {
        // Observe would-block is a single warn!(cli_summary) — level-split
        // writer routes WARN → stderr so stdout JSON stays pure (DoD-3/F4).
        // Structural: apply_exit_code only emits via cli_summary warn, not println.
        let src = include_str!("reporting.rs");
        assert!(
            src.contains("target: \"cli_summary\""),
            "would-block must emit via cli_summary"
        );
        // Ensure the de-duped path no longer double-emits eprintln for would-block.
        let apply_fn = src.split("fn apply_exit_code").nth(1).unwrap_or("");
        let apply_body = apply_fn
            .split("pub fn execute_ledger_status")
            .next()
            .unwrap_or("");
        assert!(
            !apply_body.contains("eprintln!"),
            "apply_exit_code must not eprintln (DoD-9 de-dup); body={apply_body}"
        );
        assert!(
            apply_body.contains("tracing::warn!"),
            "apply_exit_code must warn! on cli_summary"
        );
    }

    #[test]
    fn execute_ledger_export_provenance_wires_page_helper_without_full_scan() {
        let src = include_str!("reporting.rs");
        let prod = src.split("#[cfg(test)]").next().unwrap_or(src);
        let start = prod
            .find("fn execute_ledger_export_provenance(")
            .expect("execute_ledger_export_provenance must exist");
        let after = &prod[start..];
        let next_fn = after
            .find("\npub fn execute_ledger_export_public")
            .expect("execute_ledger_export_public must follow execute_ledger_export_provenance");
        let body = &after[..next_fn];
        assert!(
            body.contains("get_committed_ledger_entries_page"),
            "execute must call the page helper: {body}"
        );
        assert!(
            !body.contains("get_all_committed_ledger_entries"),
            "execute must not load the full chain: {body}"
        );
        assert!(
            !body.contains("page_provenance_entries"),
            "page_provenance_entries must be deleted: {body}"
        );
    }

    /// DoD-3 strengthening: real stream capture of `apply_exit_code` under the
    /// production level-split writer (info→stdout, warn/error→stderr).
    #[test]
    fn would_block_apply_exit_code_warn_on_stderr_not_stdout() {
        use std::io::{self, Write};
        use std::sync::{Arc, Mutex};
        use tracing::Level;
        use tracing_subscriber::Layer;
        use tracing_subscriber::fmt;
        use tracing_subscriber::fmt::writer::{MakeWriter, MakeWriterExt};
        use tracing_subscriber::layer::SubscriberExt;
        use tracing_subscriber::util::SubscriberInitExt;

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

        let stdout_buf = BufWriter::default();
        let stderr_buf = BufWriter::default();
        let stdout_capture = Arc::clone(&stdout_buf.buf);
        let stderr_capture = Arc::clone(&stderr_buf.buf);
        let writer = stderr_buf.with_max_level(Level::WARN).or_else(stdout_buf);
        let layer = fmt::layer()
            .with_writer(writer)
            .without_time()
            .with_target(false)
            .with_level(false)
            .with_filter(tracing_subscriber::filter::filter_fn(|meta| {
                meta.target() == "cli_summary"
            }));
        let _guard = tracing_subscriber::registry().with(layer).set_default();

        // Default config is observe gate — would-block warns, does not exit(1).
        let config = crate::config::model::Config::default();
        assert!(
            config.gate.is_observe(),
            "default gate must be observe for non-exiting would-block path"
        );
        apply_exit_code(
            &config,
            true,  // --exit-code
            false, // not strict
            1,     // pending
            0,
            &LifecycleSignals::default(),
        );

        let stdout = String::from_utf8_lossy(&stdout_capture.lock().unwrap()).to_string();
        let stderr = String::from_utf8_lossy(&stderr_capture.lock().unwrap()).to_string();

        assert!(
            stderr.contains("would-block") || stderr.contains("observe mode"),
            "would-block warn must land on stderr; stderr={stderr:?} stdout={stdout:?}"
        );
        assert!(
            !stdout.contains("would-block") && !stdout.contains("observe mode"),
            "would-block must not pollute stdout JSON stream; stdout={stdout:?}"
        );
        // Simulated machine payload on stdout remains parseable if only JSON is there.
        assert!(
            stdout.trim().is_empty()
                || serde_json::from_str::<serde_json::Value>(stdout.trim()).is_ok(),
            "stdout must stay JSON-pure; stdout={stdout:?}"
        );
    }

    fn strip_ansi(s: &str) -> String {
        let mut out = String::with_capacity(s.len());
        let mut chars = s.chars();
        while let Some(c) = chars.next() {
            if c == '\u{1b}' {
                if chars.next() == Some('[') {
                    for next in chars.by_ref() {
                        if next.is_ascii_alphabetic() {
                            break;
                        }
                    }
                }
            } else {
                out.push(c);
            }
        }
        out
    }

    fn open_tx(tx_id: &str, entity: &str) -> Transaction {
        Transaction {
            tx_id: tx_id.to_string(),
            operation_id: None,
            status: "PENDING".to_string(),
            category: Category::Bugfix,
            entity: entity.to_string(),
            entity_normalized: entity.to_string(),
            planned_action: None,
            session_id: "s".to_string(),
            source: "CLI".to_string(),
            started_at: "2026-01-01T00:00:00Z".to_string(),
            resolved_at: None,
            detected_at: None,
            drift_count: 0,
            first_seen_at: None,
            last_seen_at: None,
            issue_ref: None,
            snapshot_id: None,
        }
    }

    #[test]
    fn blocker_lines_list_oldest_first_and_escape_the_entity() {
        // Newest first, as `get_all_pending` lists them.
        let pending = [open_tx("new", "src/n.rs"), open_tx("old", "a\nb")];
        let lines = blocker_lines(&pending, &[], None);
        assert_eq!(lines.len(), 4);
        assert_eq!(lines[0], "[Ledgerful] Pending: a\\nb");
        assert_eq!(
            lines[1],
            "[Ledgerful]   ledgerful ledger commit old --summary \"...\" --reason \"...\""
        );
        assert_eq!(lines[2], "[Ledgerful] Pending: src/n.rs");

        // The recovery hint settles the orphan; the other one still blocks.
        let lines = blocker_lines(&pending, &[], Some("old"));
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0], "[Ledgerful] Pending: src/n.rs");
    }

    #[test]
    fn compact_status_frozen_grammar_plain() {
        let signals = LifecycleSignals::default();
        let (line, recover) = format_compact_status("/repo", 2, 0, &signals);
        assert_eq!(
            strip_ansi(&line),
            "Ledger [/repo]: 2 pending, 0 unaudited drift."
        );
        assert!(recover.is_none());
    }

    #[test]
    fn compact_status_promote_orphan_and_head_uncovered_suffixes() {
        let signals = LifecycleSignals {
            promote_orphan: true,
            head_uncovered: true,
            promote_orphan_tx_id: Some("tx-1".into()),
            promote_error: None,
        };
        let (line, recover) = format_compact_status("/repo", 1, 1, &signals);
        assert_eq!(
            strip_ansi(&line),
            "Ledger [/repo]: 1 pending, 1 unaudited drift. CRITICAL [PROMOTE_ORPHAN] CRITICAL [HEAD_UNCOVERED]"
        );
        assert_eq!(recover, Some(RECOVER_HINT));
    }

    #[test]
    fn compact_status_head_uncovered_only_has_no_recover_hint() {
        let signals = LifecycleSignals {
            promote_orphan: false,
            head_uncovered: true,
            ..Default::default()
        };
        let (line, recover) = format_compact_status("/repo", 0, 0, &signals);
        assert_eq!(
            strip_ansi(&line),
            "Ledger [/repo]: 0 pending, 0 unaudited drift. CRITICAL [HEAD_UNCOVERED]"
        );
        assert!(recover.is_none());
    }

    #[test]
    fn only_the_gate_hook_gets_another_code_for_a_block_without_work() {
        assert_eq!(blocked_exit_code(1, 0, true), 1);
        assert_eq!(blocked_exit_code(0, 1, true), 1);
        assert_eq!(blocked_exit_code(0, 0, true), GATE_OTHER_REASON_EXIT);
        // Without the hook every block stays 1.
        assert_eq!(blocked_exit_code(0, 0, false), 1);
        assert_eq!(blocked_exit_code(1, 1, false), 1);
    }
}
