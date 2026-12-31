//! Product hook template stamp + shared ensure (track 0121).
//!
//! One source of truth for marker-bounded Ledgerful gate blocks used by
//! `init`, `update --repair-hooks` product-refresh, and
//! `doctor --apply-hook-refresh`.
//!
//! Classifier: **current** | **stale** | **unknown**.
//! Replace only **stale**. Skip **unknown** / unparseable boundaries.
//! Never silent-rewrite on bare `verify` or bare `doctor`.

use camino::{Utf8Path, Utf8PathBuf};
use miette::{IntoDiagnostic, Result};
use std::fs;

use crate::commands::hook_repair::{
    HooksDirResolution, contains_legacy_gate_marker, detect_third_party_at_hooks_dir,
    detect_third_party_hook_manager, repair_content, resolve_hooks_dir,
};

/// Product template version stamped into marker comments (`:vN`).
pub const VERIFY_GATE_TEMPLATE_VERSION: u32 = 4;
pub const LEDGER_GATE_TEMPLATE_VERSION: u32 = 4;
pub const INTENT_GATE_TEMPLATE_VERSION: u32 = 3;
pub const POST_COMMIT_GATE_TEMPLATE_VERSION: u32 = 3;
pub const POST_MERGE_GATE_TEMPLATE_VERSION: u32 = 1;

pub const LEDGER_GATE_MARKER: &str = "# ledgerful-ledger-gate";
pub const VERIFY_GATE_MARKER: &str = "# ledgerful-verify-gate";
pub const INTENT_GATE_MARKER: &str = "# ledgerful-intent-gate";
pub const POST_COMMIT_GATE_MARKER: &str = "# ledgerful-post-commit-gate";
pub const POST_MERGE_GATE_MARKER: &str = "# ledgerful-post-merge-gate";

/// Label of the one block that refresh may add.
const MISSING_POST_MERGE_LABEL: &str = "post-merge:post-merge-gate (missing)";

/// Classification of an installed marker-bounded block vs the binary template.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TemplateClass {
    /// Matches the current stamped product template.
    Current,
    /// Known historical / unstamped product body — safe to replace.
    Stale,
    /// Unrecognised customisation or unparseable boundary — never rewrite.
    Unknown,
}

/// Kind of product gate block.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum GateKind {
    Ledger,
    Verify,
    Intent,
    PostCommit,
    PostMerge,
}

impl GateKind {
    pub fn marker(self) -> &'static str {
        match self {
            Self::Ledger => LEDGER_GATE_MARKER,
            Self::Verify => VERIFY_GATE_MARKER,
            Self::Intent => INTENT_GATE_MARKER,
            Self::PostCommit => POST_COMMIT_GATE_MARKER,
            Self::PostMerge => POST_MERGE_GATE_MARKER,
        }
    }

    pub fn stamp_prefix(self) -> String {
        let v = match self {
            Self::Ledger => LEDGER_GATE_TEMPLATE_VERSION,
            Self::Verify => VERIFY_GATE_TEMPLATE_VERSION,
            Self::Intent => INTENT_GATE_TEMPLATE_VERSION,
            Self::PostCommit => POST_COMMIT_GATE_TEMPLATE_VERSION,
            Self::PostMerge => POST_MERGE_GATE_TEMPLATE_VERSION,
        };
        format!("{}:v{v}", self.marker())
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ledger => "ledger-gate",
            Self::Verify => "verify-gate",
            Self::Intent => "intent-gate",
            Self::PostCommit => "post-commit-gate",
            Self::PostMerge => "post-merge-gate",
        }
    }
}

// ---------------------------------------------------------------------------
// Current product templates (stamped)
// POSIX only: each block is also written into a user's `#!/bin/sh` hook.
// ---------------------------------------------------------------------------

/// Ledger cleanliness gate (pre-commit / pre-push). `{bypass_command}` substituted.
///
/// The steps for open transactions and drift, and the bypass, come after exit 1
/// only (0874). Under `LEDGERFUL_LEDGER_GATE` the check ends with another code
/// for every other reason. Older binaries ignore it and end with 1, or with 2 in
/// strict observe mode, which keeps the steps. The code is taken with `||`, so a hook with `set -e` goes on.
pub fn ledger_gate_block(bypass_command: &str) -> String {
    format!(
        "\
# ledgerful-ledger-gate:v{LEDGER_GATE_TEMPLATE_VERSION} auto-installed by `ledgerful init`
if command -v ledgerful >/dev/null 2>&1; then
    ledgerful_gate=0
    LEDGERFUL_LEDGER_GATE=1 ledgerful ledger status --compact --exit-code --verify-signatures || ledgerful_gate=$?
    if [ \"$ledgerful_gate\" -eq 1 ] || [ \"$ledgerful_gate\" -eq 2 ]; then
        echo \"[Ledgerful] Blocked by ledger state.\"
        echo \"[Ledgerful] Resolve with:\"
        echo \"[Ledgerful]   Pending tx:  ledgerful ledger commit <tx-id> --summary '...' --reason '...'\"
        echo \"[Ledgerful]   Drift:       ledgerful ledger reconcile --all --reason '...'\"
        echo \"[Ledgerful] Fix the issues or bypass with: {bypass_command}\"
        exit 1
    fi
    if [ \"$ledgerful_gate\" -ne 0 ]; then
        echo \"[Ledgerful] Blocked: the ledger check failed for the reason above.\"
        exit 1
    fi
fi
"
    )
}

/// Pre-push only: fast scoped verify. `LEDGERFUL_PRE_PUSH` carries the remote
/// name that Git passes; see `[verify] pre_push`. Older binaries ignore it.
pub fn verify_gate_block(bypass_command: &str) -> String {
    format!(
        "\
# ledgerful-verify-gate:v{VERIFY_GATE_TEMPLATE_VERSION} fast scoped verification (pre-push only)
if command -v ledgerful >/dev/null 2>&1; then
    if ! LEDGERFUL_PRE_PUSH=\"$1\" ledgerful verify --scope fast; then
        echo \"[Ledgerful] Push blocked by verification failure.\"
        echo \"[Ledgerful] Fix the issues or bypass with: {bypass_command}\"
        exit 1
    fi
fi
"
    )
}

pub fn intent_gate_block() -> String {
    format!(
        "\
# ledgerful-intent-gate:v{INTENT_GATE_TEMPLATE_VERSION} auto-installed by `ledgerful init`
if command -v ledgerful >/dev/null 2>&1; then
    ledgerful internal hook-commit-msg \"$1\"
fi
"
    )
}

pub fn post_commit_gate_block() -> String {
    format!(
        "\
# ledgerful-post-commit-gate:v{POST_COMMIT_GATE_TEMPLATE_VERSION} auto-installed by `ledgerful init`
if command -v ledgerful >/dev/null 2>&1; then
    ledgerful internal hook-post-commit \"$@\"
fi
"
    )
}

/// `post-merge` runs the post-commit command in merge mode. No new subcommand,
/// so an older binary ignores the variable.
pub fn post_merge_gate_block() -> String {
    format!(
        "\
# ledgerful-post-merge-gate:v{POST_MERGE_GATE_TEMPLATE_VERSION} auto-installed by `ledgerful init`
if command -v ledgerful >/dev/null 2>&1; then
    LEDGERFUL_POST_MERGE=\"post-merge:${{1:-0}}\" ledgerful internal hook-post-commit || true
fi
"
    )
}

// ---------------------------------------------------------------------------
// Historical (unstamped or older stamp) product bodies — treat as stale
// ---------------------------------------------------------------------------

fn historical_ledger_gate_bodies(bypass_command: &str) -> Vec<String> {
    // Unstamped, then v3: the steps after every failure.
    let v3 = format!(
        "\
# ledgerful-ledger-gate:v3 auto-installed by `ledgerful init`
if command -v ledgerful >/dev/null 2>&1; then
    if ! ledgerful ledger status --compact --exit-code --verify-signatures; then
        echo \"[Ledgerful] Blocked by ledger state.\"
        echo \"[Ledgerful] Resolve with:\"
        echo \"[Ledgerful]   Pending tx:  ledgerful ledger commit <tx-id> --summary '...' --reason '...'\"
        echo \"[Ledgerful]   Drift:       ledgerful ledger reconcile --all --reason '...'\"
        echo \"[Ledgerful] Fix the issues or bypass with: {bypass_command}\"
        exit 1
    fi
fi
"
    );
    let unstamped = format!(
        "\
# ledgerful-ledger-gate: auto-installed by `ledgerful init`
if command -v ledgerful &>/dev/null; then
    if ! ledgerful ledger status --compact --exit-code --verify-signatures; then
        echo \"[Ledgerful] Blocked by ledger state.\"
        echo \"[Ledgerful] Resolve with:\"
        echo \"[Ledgerful]   Pending tx:  ledgerful ledger commit <tx-id> --summary '...' --reason '...'\"
        echo \"[Ledgerful]   Drift:       ledgerful ledger reconcile --all --reason '...'\"
        echo \"[Ledgerful] Fix the issues or bypass with: {bypass_command}\"
        exit 1
    fi
fi
"
    );
    vec![unstamped, v3]
}

fn historical_verify_gate_bodies(bypass_command: &str) -> Vec<String> {
    // Unstamped, then v2. Both ran the same command.
    ["", "v2"]
        .iter()
        .map(|stamp| {
            format!(
                "\
# ledgerful-verify-gate:{stamp} fast scoped verification (pre-push only)
if command -v ledgerful &>/dev/null; then
    if ! ledgerful verify --scope fast; then
        echo \"[Ledgerful] Push blocked by verification failure.\"
        echo \"[Ledgerful] Fix the issues or bypass with: {bypass_command}\"
        exit 1
    fi
fi
"
            )
        })
        .collect()
}

fn historical_intent_gate_bodies() -> Vec<String> {
    vec![
        "\
# ledgerful-intent-gate: auto-installed by `ledgerful init`
if command -v ledgerful &>/dev/null; then
    ledgerful internal hook-commit-msg \"$1\"
fi
"
        .to_string(),
    ]
}

fn historical_post_commit_gate_bodies() -> Vec<String> {
    vec![
        "\
# ledgerful-post-commit-gate: auto-installed by `ledgerful init`
if command -v ledgerful &>/dev/null; then
    ledgerful internal hook-post-commit \"$@\"
fi
"
        .to_string(),
    ]
}

fn current_body(kind: GateKind, bypass_command: &str) -> String {
    match kind {
        GateKind::Ledger => ledger_gate_block(bypass_command),
        GateKind::Verify => verify_gate_block(bypass_command),
        GateKind::Intent => intent_gate_block(),
        GateKind::PostCommit => post_commit_gate_block(),
        GateKind::PostMerge => post_merge_gate_block(),
    }
}

/// The stamped body of the last release whose blocks needed bash (`&>`).
/// Literal stamps: these are the bytes that release wrote.
fn bash_only_body(kind: GateKind, bypass_command: &str) -> Option<String> {
    match kind {
        GateKind::Ledger => Some(format!(
            "\
# ledgerful-ledger-gate:v2 auto-installed by `ledgerful init`
if command -v ledgerful &>/dev/null; then
    if ! ledgerful ledger status --compact --exit-code --verify-signatures; then
        echo \"[Ledgerful] Blocked by ledger state.\"
        echo \"[Ledgerful] Resolve with:\"
        echo \"[Ledgerful]   Pending tx:  ledgerful ledger commit <tx-id> --summary '...' --reason '...'\"
        echo \"[Ledgerful]   Drift:       ledgerful ledger reconcile --all --reason '...'\"
        echo \"[Ledgerful] Fix the issues or bypass with: {bypass_command}\"
        exit 1
    fi
fi
"
        )),
        GateKind::Verify => Some(format!(
            "\
# ledgerful-verify-gate:v3 fast scoped verification (pre-push only)
if command -v ledgerful &>/dev/null; then
    if ! LEDGERFUL_PRE_PUSH=\"$1\" ledgerful verify --scope fast; then
        echo \"[Ledgerful] Push blocked by verification failure.\"
        echo \"[Ledgerful] Fix the issues or bypass with: {bypass_command}\"
        exit 1
    fi
fi
"
        )),
        GateKind::Intent => Some(
            "\
# ledgerful-intent-gate:v2 auto-installed by `ledgerful init`
if command -v ledgerful &>/dev/null; then
    ledgerful internal hook-commit-msg \"$1\"
fi
"
            .to_string(),
        ),
        GateKind::PostCommit => Some(
            "\
# ledgerful-post-commit-gate:v2 auto-installed by `ledgerful init`
if command -v ledgerful &>/dev/null; then
    ledgerful internal hook-post-commit \"$@\"
fi
"
            .to_string(),
        ),
        GateKind::PostMerge => None,
    }
}

fn historical_bodies(kind: GateKind, bypass_command: &str) -> Vec<String> {
    let mut bodies = match kind {
        GateKind::Ledger => historical_ledger_gate_bodies(bypass_command),
        GateKind::Verify => historical_verify_gate_bodies(bypass_command),
        GateKind::Intent => historical_intent_gate_bodies(),
        GateKind::PostCommit => historical_post_commit_gate_bodies(),
        GateKind::PostMerge => Vec::new(),
    };
    bodies.extend(bash_only_body(kind, bypass_command));
    bodies
}

fn normalize_block(s: &str) -> String {
    s.replace("\r\n", "\n").trim().to_string()
}

/// Classify an extracted block body (including its marker line).
pub fn classify_block(kind: GateKind, block: &str, bypass_command: &str) -> TemplateClass {
    let norm = normalize_block(block);
    if norm.is_empty() {
        return TemplateClass::Unknown;
    }
    let current = normalize_block(&current_body(kind, bypass_command));
    if norm == current {
        return TemplateClass::Current;
    }
    for hist in historical_bodies(kind, bypass_command) {
        if norm == normalize_block(&hist) {
            return TemplateClass::Stale;
        }
    }
    // Marker present but body does not match any known product template.
    TemplateClass::Unknown
}

// ---------------------------------------------------------------------------
// Marker-bounded extraction (marker → matching closing fi boundary)
// ---------------------------------------------------------------------------

/// Outcome of attempting to extract a marker-bounded product block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MarkerExtract {
    /// Marker string not present in content.
    Absent,
    /// Marker present but matching `fi` boundary could not be resolved.
    Unparseable { reason: String },
    /// Marker-bounded block from `start..end` (byte offsets into content).
    Found {
        start: usize,
        end: usize,
        block: String,
    },
}

/// Extract the first marker-bounded block for `kind` from hook content.
///
/// Boundary: from the marker line through the matching `fi` nest of the outer
/// `if command -v ledgerful` block (product templates use two closing `fi`).
/// End is exclusive and may include a single trailing newline after the last
/// `fi` for clean replace. Offsets are CRLF-safe.
pub fn extract_marker_block(content: &str, kind: GateKind) -> MarkerExtract {
    let marker = kind.marker();
    let Some(start) = content.find(marker) else {
        return MarkerExtract::Absent;
    };
    // Walk back to start of line if marker is mid-line (should not happen).
    let line_start = content[..start].rfind('\n').map(|i| i + 1).unwrap_or(0);

    // From the marker line, count `if`/`fi` shell keywords to find block end.
    let rest = &content[line_start..];
    let mut depth: i32 = 0;
    let mut saw_if = false;
    let mut end_rel: Option<usize> = None;
    let mut offset = 0usize;

    for line in rest.lines() {
        let line_len = line.len();
        let after_content = offset + line_len;
        // CRLF-safe: str::lines() strips endings; advance by the real ending length.
        let ending_len = line_ending_len(rest, after_content);
        let line_with_nl = after_content + ending_len;

        let t = line.trim();
        // Shell keywords: crude but matches product templates and known history.
        // Also accept `fi\r` residue if any caller passes un-normalized content
        // (lines() already strips `\r`).
        if t.starts_with("if ") || t == "if" {
            depth += 1;
            saw_if = true;
        } else if t == "fi" {
            depth -= 1;
            if saw_if && depth == 0 {
                end_rel = Some(line_with_nl.min(rest.len()));
                break;
            }
        }
        offset = line_with_nl;
    }

    let Some(end_rel) = end_rel else {
        // Marker present but no matching closing `fi` — refuse rewrite.
        return MarkerExtract::Unparseable {
            reason: "unrecognised block boundary".to_string(),
        };
    };
    let end = line_start + end_rel;
    // Swallow one trailing newline after the block for clean replace (LF or CRLF).
    let end = end + line_ending_len(content, end);
    let block = content[line_start..end].to_string();
    MarkerExtract::Found {
        start: line_start,
        end,
        block,
    }
}

/// Byte length of the line ending at `pos` in `s` (`\r\n` → 2, `\n`/`\r` → 1, else 0).
pub(crate) fn line_ending_len(s: &str, pos: usize) -> usize {
    if pos >= s.len() {
        return 0;
    }
    let bytes = s.as_bytes();
    if bytes[pos] == b'\r' && bytes.get(pos + 1) == Some(&b'\n') {
        2
    } else if bytes[pos] == b'\n' || bytes[pos] == b'\r' {
        1
    } else {
        0
    }
}

/// Result of ensuring one gate kind in one hook file's content.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EnsureAction {
    AlreadyCurrent,
    Refreshed,
    SkippedUnknown {
        snippet: String,
    },
    /// Marker present but boundary unparseable — never rewrite; surface reason.
    SkippedUnparseable {
        reason: String,
        snippet: String,
    },
    MarkerAbsent,
}

/// Replace a stale block in-place; leave current/unknown/absent alone.
pub fn ensure_block_in_content(
    content: &str,
    kind: GateKind,
    bypass_command: &str,
) -> (String, EnsureAction) {
    match extract_marker_block(content, kind) {
        MarkerExtract::Absent => (content.to_string(), EnsureAction::MarkerAbsent),
        MarkerExtract::Unparseable { reason } => {
            // Spec §2.5 option A #4: skip with clear message + recommended snippet.
            let mut snippet = current_body(kind, bypass_command);
            if !snippet.ends_with('\n') {
                snippet.push('\n');
            }
            (
                content.to_string(),
                EnsureAction::SkippedUnparseable { reason, snippet },
            )
        }
        MarkerExtract::Found { start, end, block } => {
            match classify_block(kind, &block, bypass_command) {
                TemplateClass::Current => (content.to_string(), EnsureAction::AlreadyCurrent),
                TemplateClass::Stale => {
                    let replacement = {
                        let mut b = current_body(kind, bypass_command);
                        if !b.ends_with('\n') {
                            b.push('\n');
                        }
                        b
                    };
                    let mut out = String::with_capacity(content.len() + replacement.len());
                    out.push_str(&content[..start]);
                    // Preserve a leading newline if we are mid-file and replacement
                    // does not already start after one.
                    if start > 0 && !content[..start].ends_with('\n') {
                        out.push('\n');
                    }
                    out.push_str(&replacement);
                    if end < content.len()
                        && !out.ends_with('\n')
                        && !content[end..].starts_with('\n')
                        && !content[end..].starts_with('\r')
                    {
                        out.push('\n');
                    }
                    out.push_str(&content[end..]);
                    (out, EnsureAction::Refreshed)
                }
                TemplateClass::Unknown => {
                    let snippet: String = block.lines().take(6).collect::<Vec<_>>().join("\n");
                    (
                        content.to_string(),
                        EnsureAction::SkippedUnknown { snippet },
                    )
                }
            }
        }
    }
}

/// Which gates apply to a given hook filename.
pub fn gates_for_hook(hook_name: &str) -> Vec<GateKind> {
    match hook_name {
        "pre-commit" => vec![GateKind::Ledger],
        "pre-push" => vec![GateKind::Ledger, GateKind::Verify],
        "commit-msg" => vec![GateKind::Intent],
        "post-commit" => vec![GateKind::PostCommit],
        "post-merge" => vec![GateKind::PostMerge],
        _ => Vec::new(),
    }
}

fn bypass_for_hook(hook_name: &str) -> &'static str {
    match hook_name {
        "pre-commit" => "git commit --no-verify",
        "pre-push" => "git push --no-verify",
        _ => "git commit --no-verify",
    }
}

/// Report from a product-template refresh pass over a repo's hooks.
#[derive(Debug, Clone, Default)]
pub struct HookTemplateRefreshReport {
    /// Labels like `pre-push:verify-gate`.
    pub refreshed: Vec<String>,
    pub already_current: Vec<String>,
    /// `(label, reason_or_snippet)`.
    pub skipped_unknown: Vec<(String, String)>,
    /// Third-party / outside-repo / cannot-look refuse reason.
    pub refused: Option<String>,
    pub dry_run: bool,
    pub discovery_notes: Vec<String>,
    /// Repo-relative hooks dir (`/` separators) when resolution was `Found`.
    pub hooks_dir: Option<String>,
}

impl HookTemplateRefreshReport {
    pub fn empty(dry_run: bool) -> Self {
        Self {
            dry_run,
            ..Default::default()
        }
    }

    pub fn is_noop(&self) -> bool {
        self.refreshed.is_empty()
            && self.skipped_unknown.is_empty()
            && self.refused.is_none()
            && self.discovery_notes.is_empty()
    }
}

fn is_absolute_display(path: &str) -> bool {
    let p = path.replace('\\', "/");
    p.starts_with('/') || (p.len() >= 2 && p.as_bytes()[1] == b':')
}

fn looks_like_git_hooks(path: &str) -> bool {
    let p = path.replace('\\', "/");
    p.ends_with("/.git/hooks") || p == ".git/hooks"
}

/// Repo-relative `/` form, or a logical `.git/hooks` for commondir hooks
/// that sit outside the worktree. Never returns an empty or absolute path.
fn repo_relative_slash(root: &Utf8Path, path: &Utf8Path) -> Option<String> {
    let from_prefix = if let Ok(rel) = path.strip_prefix(root) {
        Some(rel.as_str().replace('\\', "/"))
    } else {
        let root_s = root.as_str().replace('\\', "/");
        let root_trimmed = root_s.trim_end_matches('/');
        let path_s = path.as_str().replace('\\', "/");
        if !root_trimmed.is_empty()
            && path_s.starts_with(root_trimmed)
            && path_s[root_trimmed.len()..].starts_with('/')
        {
            Some(
                path_s[root_trimmed.len()..]
                    .trim_start_matches('/')
                    .to_string(),
            )
        } else {
            None
        }
    };
    let candidate = match from_prefix {
        Some(rel) => rel.trim_end_matches('/').to_string(),
        None => {
            let path_s = path.as_str().replace('\\', "/");
            if looks_like_git_hooks(&path_s) {
                return Some(".git/hooks".to_string());
            }
            return None;
        }
    };
    if candidate.is_empty() {
        return None;
    }
    if is_absolute_display(&candidate) {
        if looks_like_git_hooks(&candidate) {
            return Some(".git/hooks".to_string());
        }
        return None;
    }
    Some(candidate.replace('\\', "/"))
}

/// Refresh stale product templates under the resolved hooks dir.
///
/// Refuses third-party managers and outside-repo hooksPath. Upgrades existing
/// marker blocks; the only block it adds is post-merge beside post-commit.
pub fn refresh_product_templates_at(
    repo_root: &Utf8Path,
    dry_run: bool,
) -> Result<HookTemplateRefreshReport> {
    let mut report = HookTemplateRefreshReport::empty(dry_run);

    if let Some(manager) = detect_third_party_hook_manager(repo_root) {
        report.refused = Some(format!(
            "third-party hook manager '{}' owns hooks; paste the product snippet from docs or configure {} to call ledgerful (refusing rewrite)",
            manager.name(),
            manager.name()
        ));
        return Ok(report);
    }

    let hooks_dir = match resolve_hooks_dir(repo_root) {
        HooksDirResolution::Found { hooks_dir } => {
            report.hooks_dir = repo_relative_slash(repo_root, &hooks_dir);
            hooks_dir
        }
        HooksDirResolution::OutsideRepo { hooks_dir } => {
            report.refused = Some(format!(
                "hooks path '{hooks_dir}' is outside the repository; refusing rewrite"
            ));
            return Ok(report);
        }
        HooksDirResolution::CannotLook { reason } => {
            report
                .discovery_notes
                .push(format!("cannot resolve hooks directory: {reason}"));
            return Ok(report);
        }
    };

    // Nested husky (e.g. apps/api/.husky/_ via core.hooksPath) — same guard as legacy repair.
    if let Some(manager) = detect_third_party_at_hooks_dir(&hooks_dir) {
        report.refused = Some(format!(
            "third-party hook manager '{}' detected at resolved hooks path; paste the product snippet from docs or configure {} to call ledgerful (refusing rewrite)",
            manager.name(),
            manager.name()
        ));
        report.discovery_notes.push(format!(
            "refused rewrite under resolved hooks path '{hooks_dir}'"
        ));
        return Ok(report);
    }

    if !hooks_dir.is_dir() {
        report.discovery_notes.push(format!(
            "hooks directory '{hooks_dir}' does not exist or is not a directory"
        ));
        return Ok(report);
    }

    refresh_hooks_in_dir(&hooks_dir, dry_run, &mut report)?;
    add_missing_post_merge(&hooks_dir, dry_run, &mut report);
    report.refreshed.sort();
    report.already_current.sort();
    report.skipped_unknown.sort_by(|a, b| a.0.cmp(&b.0));
    report.discovery_notes.sort();
    Ok(report)
}

fn refresh_hooks_in_dir(
    hooks_dir: &Utf8Path,
    dry_run: bool,
    report: &mut HookTemplateRefreshReport,
) -> Result<()> {
    let entries = fs::read_dir(hooks_dir.as_std_path()).into_diagnostic()?;
    let mut files: Vec<Utf8PathBuf> = Vec::new();
    for entry in entries {
        let entry = entry.into_diagnostic()?;
        let path = entry.path();
        if path.is_dir() {
            continue;
        }
        let Ok(utf8) = Utf8PathBuf::from_path_buf(path) else {
            continue;
        };
        let Some(name) = utf8.file_name() else {
            continue;
        };
        if name.ends_with(".sample") {
            continue;
        }
        if gates_for_hook(name).is_empty() {
            continue;
        }
        files.push(utf8);
    }
    files.sort();

    for hook_path in files {
        let name = hook_path.file_name().unwrap_or("").to_string();
        let content = match fs::read_to_string(hook_path.as_std_path()) {
            Ok(content) => content,
            // A user's own post-merge must not stop the refresh of the others.
            Err(_) if name == "post-merge" => continue,
            Err(e) => return Err(e).into_diagnostic(),
        };
        let bypass = bypass_for_hook(&name);
        let mut next = content.clone();
        let mut any_write = false;

        for kind in gates_for_hook(&name) {
            let label = format!("{name}:{}", kind.as_str());
            let (updated, action) = ensure_block_in_content(&next, kind, bypass);
            match action {
                EnsureAction::AlreadyCurrent => {
                    report.already_current.push(label);
                }
                EnsureAction::Refreshed => {
                    report.refreshed.push(label);
                    next = updated;
                    any_write = true;
                }
                EnsureAction::SkippedUnknown { snippet } => {
                    report.skipped_unknown.push((
                        label,
                        format!(
                            "unrecognised block boundary or customised body; not rewritten. Snippet:\n{snippet}"
                        ),
                    ));
                }
                EnsureAction::SkippedUnparseable { reason, snippet } => {
                    report.skipped_unknown.push((
                        label,
                        format!("{reason}; not rewritten. Recommended snippet:\n{snippet}"),
                    ));
                }
                EnsureAction::MarkerAbsent => {
                    // Product refresh does not install missing gates.
                }
            }
        }

        if any_write && !dry_run {
            fs::write(hook_path.as_std_path(), &next).into_diagnostic()?;
        }
    }

    Ok(())
}

// ---------------------------------------------------------------------------
// The post-merge block: the one block that may be written into an existing
// project, because without it a merge commit leaves its entry pending.
// ---------------------------------------------------------------------------

/// Outcome of writing the post-merge block into a hooks directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PostMergeInstall {
    Present,
    /// Written, or would be in a dry run. `note` says why it may not run.
    Added {
        note: Option<String>,
    },
    /// The user's file was left alone.
    Skipped {
        reason: String,
    },
}

/// Used by `init` and by refresh.
pub(crate) fn install_post_merge_gate(
    hooks_dir: &Utf8Path,
    dry_run: bool,
) -> Result<PostMergeInstall> {
    let path = hooks_dir.join("post-merge");
    let block = post_merge_gate_block();
    let skipped = |why: &str| PostMergeInstall::Skipped {
        reason: format!("{why}; not written. Recommended snippet:\n{block}"),
    };

    // The file behind a link can belong to other repositories.
    let linked = path.as_std_path().is_symlink();
    if !linked && !path.as_std_path().exists() {
        if !dry_run {
            fs::write(path.as_std_path(), format!("#!/bin/sh\n\n{block}")).into_diagnostic()?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(path.as_std_path(), fs::Permissions::from_mode(0o755))
                    .into_diagnostic()?;
            }
        }
        return Ok(PostMergeInstall::Added { note: None });
    }

    let existing = match fs::read_to_string(path.as_std_path()) {
        Ok(existing) => existing,
        Err(e) => return Ok(skipped(&format!("post-merge cannot be read as text ({e})"))),
    };
    if existing.contains(POST_MERGE_GATE_MARKER) {
        return Ok(PostMergeInstall::Present);
    }
    if linked {
        return Ok(skipped("post-merge is a symbolic link"));
    }
    let next = match insert_post_merge_block(&existing, &block) {
        Ok(next) => next,
        Err(why) => return Ok(skipped(why)),
    };
    if !dry_run {
        fs::write(path.as_std_path(), next).into_diagnostic()?;
    }
    Ok(PostMergeInstall::Added {
        note: not_executable_note(&path),
    })
}

/// The mode of a user's file is theirs; only say that Git will not run it.
fn not_executable_note(path: &Utf8Path) -> Option<String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(meta) = fs::metadata(path.as_std_path())
            && meta.permissions().mode() & 0o111 == 0
        {
            return Some("post-merge is not executable, so Git does not run it".to_string());
        }
    }
    let _ = path;
    None
}

/// Insert directly after the shebang, so a user's `exit` or `exec` cannot skip
/// the block. Keeps the file's line ends.
fn insert_post_merge_block(
    existing: &str,
    block: &str,
) -> std::result::Result<String, &'static str> {
    let shebang = existing.starts_with("#!");
    if shebang && !has_posix_shell_shebang(existing) {
        return Err("post-merge is not a sh, bash, dash or zsh script");
    }
    if is_polyglot(existing) {
        return Err("post-merge is a polyglot script");
    }
    let mut code = existing
        .lines()
        .skip(usize::from(shebang))
        .map(str::trim_start)
        .filter(|line| !line.is_empty() && !line.starts_with('#'));
    // Our block would run before the user's PATH and might not find the binary.
    if code.any(|line| {
        line.split(|c: char| c.is_whitespace() || c == ';')
            .any(|word| word.starts_with("PATH=") || word.starts_with("PATH+="))
    }) {
        return Err("post-merge sets PATH");
    }

    let eol = if existing.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    };
    let head = if shebang {
        existing.find('\n').map_or(existing.len(), |i| i + 1)
    } else {
        0
    };
    let mut out = existing[..head].to_string();
    if shebang && !out.ends_with('\n') {
        out.push_str(eol);
    }
    out.push_str(&block.replace('\n', eol));
    out.push_str(&existing[head..]);
    Ok(out)
}

/// A block may be appended: a shell script, or no shebang (Git runs it with sh).
pub(crate) fn takes_shell_block(content: &str) -> bool {
    (!content.starts_with("#!") || has_posix_shell_shebang(content)) && !is_polyglot(content)
}

/// A shell shebang in front of another language.
fn is_polyglot(content: &str) -> bool {
    content
        .lines()
        .skip(usize::from(content.starts_with("#!")))
        .map(str::trim_start)
        .find(|line| !line.is_empty() && !line.starts_with('#'))
        .is_some_and(|first| {
            first.starts_with("''''") || first.starts_with("\":\"") || first.starts_with("':'")
        })
}

fn has_posix_shell_shebang(content: &str) -> bool {
    matches!(
        shebang_program(content).as_deref(),
        Some("sh" | "bash" | "dash" | "zsh")
    )
}

/// The file name of the program that the first line runs, also through `env`.
fn shebang_program(content: &str) -> Option<String> {
    let line = content.lines().next().unwrap_or("");
    let mut words = line.trim_start_matches("#!").split_whitespace();
    let base = |word: &str| word.rsplit('/').next().unwrap_or("").to_string();
    let mut program = words.next().map(base);
    if program.as_deref() == Some("env") {
        program = words
            .find(|word| !word.starts_with('-') && !word.contains('='))
            .map(base);
    }
    program
}

/// The last bash-only block does its work where bash runs the hook.
fn works_as_it_is(kind: GateKind, block: &str, hook: &str, bypass_command: &str) -> bool {
    hook.starts_with("#!")
        && shebang_program(hook).as_deref() == Some("bash")
        && bash_only_body(kind, bypass_command)
            .is_some_and(|body| normalize_block(&body) == normalize_block(block))
}

/// Ledgerful's post-commit block is installed and no post-merge block is.
fn lacks_post_merge(hooks_dir: &Utf8Path) -> bool {
    let has = |name: &str, marker: &str| {
        fs::read_to_string(hooks_dir.join(name).as_std_path())
            .is_ok_and(|content| content.contains(marker))
    };
    has("post-commit", POST_COMMIT_GATE_MARKER) && !has("post-merge", POST_MERGE_GATE_MARKER)
}

fn add_missing_post_merge(
    hooks_dir: &Utf8Path,
    dry_run: bool,
    report: &mut HookTemplateRefreshReport,
) {
    if !lacks_post_merge(hooks_dir) {
        return;
    }
    let label = MISSING_POST_MERGE_LABEL.to_string();
    match install_post_merge_gate(hooks_dir, dry_run) {
        Ok(PostMergeInstall::Present) => {}
        Ok(PostMergeInstall::Added { note }) => {
            report.refreshed.push(label);
            report.discovery_notes.extend(note);
        }
        Ok(PostMergeInstall::Skipped { reason }) => report.skipped_unknown.push((label, reason)),
        Err(e) => report
            .skipped_unknown
            .push((label, format!("post-merge could not be written: {e}"))),
    }
}

/// Doctor findings for product template stamp drift (Info + Gate).
///
/// Does **not** extend legacy-only findings. Code `hook-template-stale`.
/// Severity Info so `readyForPublish` stays true.
pub fn hook_template_stale_findings(
    repo_root: &Utf8Path,
) -> Vec<crate::commands::doctor::DoctorFinding> {
    use crate::commands::doctor::{DoctorCategory, DoctorFinding};

    let mut findings = Vec::new();

    // Third-party / outside: still detect if we can read files, but prefer a
    // non-apply path message. Spec: refuse apply; detect can still surface.
    let hooks_dir = match resolve_hooks_dir(repo_root) {
        HooksDirResolution::Found { hooks_dir } => hooks_dir,
        HooksDirResolution::OutsideRepo { .. } | HooksDirResolution::CannotLook { .. } => {
            return findings;
        }
    };
    if !hooks_dir.is_dir() {
        return findings;
    }

    let entries = match fs::read_dir(hooks_dir.as_std_path()) {
        Ok(e) => e,
        Err(_) => return findings,
    };

    let mut stale_labels = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            continue;
        }
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("")
            .to_string();
        if name.ends_with(".sample") {
            continue;
        }
        let kinds = gates_for_hook(&name);
        if kinds.is_empty() {
            continue;
        }
        let Ok(content) = fs::read_to_string(&path) else {
            continue;
        };
        let bypass = bypass_for_hook(&name);
        for kind in kinds {
            if let MarkerExtract::Found { block, .. } = extract_marker_block(&content, kind)
                && classify_block(kind, &block, bypass) == TemplateClass::Stale
                && !works_as_it_is(kind, &block, &content, bypass)
            {
                stale_labels.push(format!("{name}:{}", kind.as_str()));
            }
        }
    }

    // Refresh refuses under a hook manager, so do not advise it there.
    if detect_third_party_hook_manager(repo_root).is_none()
        && detect_third_party_at_hooks_dir(&hooks_dir).is_none()
        && lacks_post_merge(&hooks_dir)
    {
        stale_labels.push(MISSING_POST_MERGE_LABEL.to_string());
    }

    if !stale_labels.is_empty() {
        stale_labels.sort();
        let list = stale_labels.join(", ");
        findings.push(DoctorFinding::warn(
            "hook-template-stale",
            DoctorCategory::Gate,
            format!(
                "Ledgerful hook product template(s) are stale or missing ({list}). Run `ledgerful doctor --apply-hook-refresh` (or `ledgerful update --repair-hooks`) to refresh known marker-bounded blocks and add a missing post-merge block. Third-party managers are refused — paste the snippet from docs."
            ),
        ));
    }

    findings.sort_by(|a, b| a.code.cmp(&b.code).then(a.message.cmp(&b.message)));
    findings
}

/// Human summary for apply / dry-run.
pub fn print_refresh_report(report: &HookTemplateRefreshReport) {
    use owo_colors::{OwoColorize, Stream, Style};

    if let Some(reason) = &report.refused {
        println!(
            "{} {reason}",
            "REFUSED:".if_supports_color(Stream::Stdout, |s| s.style(Style::new().yellow().bold()))
        );
        return;
    }
    for note in &report.discovery_notes {
        println!(
            "{} {note}",
            "WARN:".if_supports_color(Stream::Stdout, |s| s.style(Style::new().yellow().bold()))
        );
    }
    let prefix = if report.dry_run {
        "DRY-RUN"
            .if_supports_color(Stream::Stdout, |s| s.style(Style::new().yellow().bold()))
            .to_string()
    } else {
        "DONE"
            .if_supports_color(Stream::Stdout, |s| s.style(Style::new().green().bold()))
            .to_string()
    };
    if report.refreshed.is_empty()
        && report.already_current.is_empty()
        && report.skipped_unknown.is_empty()
    {
        println!("{prefix} No product hook templates to refresh.");
        return;
    }
    let verb = if report.dry_run {
        "Would refresh"
    } else {
        "Refreshed"
    };
    println!(
        "{prefix} {verb} {} block(s): {}",
        report.refreshed.len(),
        if report.refreshed.is_empty() {
            "(none)".to_string()
        } else {
            report.refreshed.join(", ")
        }
    );
    if !report.already_current.is_empty() {
        println!("  Already current: {}", report.already_current.join(", "));
    }
    for (label, reason) in &report.skipped_unknown {
        println!(
            "{} skipped {label}: {reason}",
            "SKIP:".if_supports_color(Stream::Stdout, |s| s.style(Style::new().yellow().bold()))
        );
    }
    if report.refreshed.is_empty()
        && report.skipped_unknown.is_empty()
        && !report.already_current.is_empty()
    {
        println!(
            "{} Hook product templates already current.",
            "OK:".if_supports_color(Stream::Stdout, |s| s.style(Style::new().green().bold()))
        );
    }
}

const PREVIEW_KIND: &str = "hookRefreshPreview";
const PREVIEW_FOOTER: &str = "Dry-run completed. No hook files were modified.";

fn short_refresh_reason(reason: &str) -> String {
    let first = reason.lines().next().unwrap_or(reason);
    first
        .trim_end_matches(" Recommended snippet:")
        .trim_end_matches(" Snippet:")
        .trim()
        .to_string()
}

fn hook_name_from_label(label: &str) -> &str {
    label.split(':').next().unwrap_or(label)
}

fn preview_item_path(report: &HookTemplateRefreshReport, label: &str) -> String {
    let hook = hook_name_from_label(label);
    match &report.hooks_dir {
        Some(dir) if !dir.is_empty() => format!("{dir}/{hook}"),
        _ => hook.to_string(),
    }
}

fn preview_is_noop(report: &HookTemplateRefreshReport) -> bool {
    report.refused.is_none()
        && report.refreshed.is_empty()
        && report.already_current.is_empty()
        && report.skipped_unknown.is_empty()
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct HookRefreshPreviewItem {
    label: String,
    path: String,
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct HookRefreshPreviewSkip {
    label: String,
    reason: String,
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct HookRefreshPreviewJson {
    schema_version: u32,
    kind: &'static str,
    executed: bool,
    dry_run: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    would_refresh: Vec<HookRefreshPreviewItem>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    already_current: Vec<HookRefreshPreviewItem>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    skipped_unknown: Vec<HookRefreshPreviewSkip>,
    #[serde(skip_serializing_if = "Option::is_none")]
    refused: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    discovery_notes: Vec<String>,
    #[serde(skip_serializing_if = "option_blank")]
    hooks_dir: Option<String>,
}

fn option_blank(value: &Option<String>) -> bool {
    value.as_ref().is_none_or(String::is_empty)
}

fn labeled_preview_items(
    labels: &[String],
    report: &HookTemplateRefreshReport,
) -> Vec<HookRefreshPreviewItem> {
    let mut items: Vec<HookRefreshPreviewItem> = labels
        .iter()
        .map(|label| HookRefreshPreviewItem {
            label: label.clone(),
            path: preview_item_path(report, label),
        })
        .collect();
    items.sort_by(|a, b| a.label.cmp(&b.label).then(a.path.cmp(&b.path)));
    items
}

/// Isolated doctor `--apply-hook-refresh --dry-run` human preview (0373).
pub fn format_hook_refresh_preview(report: &HookTemplateRefreshReport) -> String {
    let mut out = String::new();
    for note in &report.discovery_notes {
        out.push_str(&format!("WARN: {note}\n"));
    }
    if let Some(reason) = &report.refused {
        out.push_str(&format!("REFUSED: {reason}\n"));
        out.push_str(PREVIEW_FOOTER);
        out.push('\n');
        return out;
    }
    if preview_is_noop(report) {
        out.push_str("DRY-RUN No product hook templates to refresh.\n");
        out.push_str(PREVIEW_FOOTER);
        out.push('\n');
        return out;
    }
    let would = labeled_preview_items(&report.refreshed, report);
    if !would.is_empty() {
        out.push_str(&format!(
            "DRY-RUN Would refresh {} block(s):\n",
            would.len()
        ));
        for item in &would {
            out.push_str(&format!("  {} ({})\n", item.label, item.path));
        }
    }
    let current = labeled_preview_items(&report.already_current, report);
    if !current.is_empty() {
        out.push_str(&format!("Already current: {}\n", current.len()));
        for item in &current {
            out.push_str(&format!("  {} ({})\n", item.label, item.path));
        }
    }
    let mut skips = report.skipped_unknown.clone();
    skips.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.cmp(&b.1)));
    for (label, reason) in &skips {
        out.push_str(&format!(
            "SKIP: skipped {label}: {}\n",
            short_refresh_reason(reason)
        ));
    }
    out.push_str(PREVIEW_FOOTER);
    out.push('\n');
    out
}

/// Print the isolated doctor dry-run preview (not used by `update --repair-hooks`).
pub fn print_hook_refresh_preview(report: &HookTemplateRefreshReport) {
    print!("{}", format_hook_refresh_preview(report));
}

pub fn hook_refresh_preview_json(report: &HookTemplateRefreshReport) -> Result<String> {
    let would_refresh = labeled_preview_items(&report.refreshed, report);
    let already_current = labeled_preview_items(&report.already_current, report);
    let mut skipped_unknown: Vec<HookRefreshPreviewSkip> = report
        .skipped_unknown
        .iter()
        .map(|(label, reason)| HookRefreshPreviewSkip {
            label: label.clone(),
            reason: short_refresh_reason(reason),
        })
        .collect();
    skipped_unknown.sort_by(|a, b| a.label.cmp(&b.label).then(a.reason.cmp(&b.reason)));
    let mut discovery_notes = report.discovery_notes.clone();
    discovery_notes.sort();
    let body = HookRefreshPreviewJson {
        schema_version: 1,
        kind: PREVIEW_KIND,
        executed: false,
        dry_run: true,
        would_refresh,
        already_current,
        skipped_unknown,
        refused: report.refused.clone(),
        discovery_notes,
        hooks_dir: report.hooks_dir.clone(),
    };
    let pretty = serde_json::to_string_pretty(&body).into_diagnostic()?;
    Ok(format!("{pretty}\n"))
}

pub fn print_hook_refresh_preview_json(report: &HookTemplateRefreshReport) -> Result<()> {
    print!("{}", hook_refresh_preview_json(report)?);
    Ok(())
}

/// Ensure a single gate in a hook file path (used by init). Returns true when
/// a write occurred (append or refresh).
pub fn ensure_gate_on_hook_file(
    hook_path: &Utf8Path,
    kind: GateKind,
    bypass_command: &str,
    append_if_absent: bool,
) -> Result<bool> {
    if !hook_path.exists() {
        return Ok(false);
    }
    let mut existing = fs::read_to_string(hook_path.as_std_path()).into_diagnostic()?;
    let mut wrote = false;
    // 0206-A1: a living `# <legacy>-*-gate` is an alias of the current marker.
    // Must rewrite (not merely search) before `kind.marker()`; otherwise
    // `append_if_absent=false` is a silent no-op (`EnsureAction::MarkerAbsent`).
    if contains_legacy_gate_marker(&existing) {
        let (rewritten, changed, _near_misses) = repair_content(&existing);
        if changed {
            fs::write(hook_path.as_std_path(), &rewritten).into_diagnostic()?;
            existing = rewritten;
            wrote = true;
        }
    }
    if existing.contains(kind.marker()) {
        let (updated, action) = ensure_block_in_content(&existing, kind, bypass_command);
        match action {
            EnsureAction::Refreshed => {
                fs::write(hook_path.as_std_path(), updated).into_diagnostic()?;
                return Ok(true);
            }
            EnsureAction::SkippedUnknown { snippet } => {
                eprintln!(
                    "INFO: hook {} has customised {} block; not rewritten. Snippet:\n{}",
                    hook_path.file_name().unwrap_or("hook"),
                    kind.as_str(),
                    snippet
                );
                return Ok(false);
            }
            EnsureAction::SkippedUnparseable { reason, snippet } => {
                eprintln!(
                    "INFO: hook {} {} {}; not rewritten. Recommended snippet:\n{}",
                    hook_path.file_name().unwrap_or("hook"),
                    kind.as_str(),
                    reason,
                    snippet
                );
                return Ok(false);
            }
            EnsureAction::AlreadyCurrent | EnsureAction::MarkerAbsent => return Ok(wrote),
        }
    }
    if append_if_absent {
        use std::io::Write as _;
        let mut file = fs::OpenOptions::new()
            .append(true)
            .open(hook_path.as_std_path())
            .into_diagnostic()?;
        let block = current_body(kind, bypass_command);
        let block = format!("\n{block}");
        file.write_all(block.as_bytes()).into_diagnostic()?;
        return Ok(true);
    }
    Ok(wrote)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hook_template_pre_push_has_no_early_exit_zero() {
        let bypass = "git push --no-verify";
        // Same order as the writer: ledger gate then verify gate
        // (`gates_for_hook("pre-push")` / init install).
        let assembled = format!("{}{}", ledger_gate_block(bypass), verify_gate_block(bypass));
        let ledger_at = assembled
            .find(LEDGER_GATE_MARKER)
            .expect("assembled pre-push must contain # ledgerful-ledger-gate");
        let prefix = &assembled[..ledger_at];
        assert!(
            !prefix.contains("exit 0"),
            "no exit 0 before first # ledgerful-ledger-gate; prefix={prefix:?}"
        );
    }

    #[test]
    fn classify_current_stamped_verify() {
        let body = verify_gate_block("git push --no-verify");
        assert_eq!(
            classify_block(GateKind::Verify, &body, "git push --no-verify"),
            TemplateClass::Current
        );
        assert!(body.contains("# ledgerful-verify-gate:v4"));
        assert!(body.contains("LEDGERFUL_PRE_PUSH=\"$1\" ledgerful verify --scope fast;"));
        assert!(body.contains("# ledgerful-verify-gate")); // prefix for contains checks
    }

    #[test]
    fn classify_historical_unstamped_verify_as_stale() {
        let hist = &historical_verify_gate_bodies("git push --no-verify")[0];
        assert!(!hist.contains(":v2"));
        assert_eq!(
            classify_block(GateKind::Verify, hist, "git push --no-verify"),
            TemplateClass::Stale
        );
    }

    #[test]
    fn classify_v2_verify_as_stale() {
        let hist = &historical_verify_gate_bodies("git push --no-verify")[1];
        assert!(hist.starts_with("# ledgerful-verify-gate:v2 "), "{hist}");
        assert_eq!(
            classify_block(GateKind::Verify, hist, "git push --no-verify"),
            TemplateClass::Stale
        );
    }

    #[test]
    fn classify_v3_ledger_gate_as_stale() {
        let bypass = "git commit --no-verify";
        let v3 = &historical_ledger_gate_bodies(bypass)[1];
        assert!(v3.starts_with("# ledgerful-ledger-gate:v3 "), "{v3}");
        assert_eq!(
            classify_block(GateKind::Ledger, v3, bypass),
            TemplateClass::Stale
        );
        let current = ledger_gate_block(bypass);
        assert!(
            current.starts_with("# ledgerful-ledger-gate:v4 "),
            "{current}"
        );
        assert!(current.contains("-eq 1 ] || "), "{current}");
        assert_eq!(
            classify_block(GateKind::Ledger, &current, bypass),
            TemplateClass::Current
        );
        // The whole block, with its nested ifs, is what a refresh replaces.
        let hook = format!("#!/bin/sh\n{current}echo after\n");
        assert!(matches!(
            extract_marker_block(&hook, GateKind::Ledger),
            MarkerExtract::Found { block, .. } if block == current
        ));
    }

    #[test]
    fn classify_custom_verify_as_unknown() {
        let custom = "\
# ledgerful-verify-gate: full quality gate before push
if command -v ledgerful &>/dev/null; then
    if ! ledgerful verify; then
        exit 1
    fi
fi
";
        assert_eq!(
            classify_block(GateKind::Verify, custom, "git push --no-verify"),
            TemplateClass::Unknown
        );
    }

    #[test]
    fn ensure_replaces_stale_preserves_surrounding() {
        let hist = historical_verify_gate_bodies("git push --no-verify")[0].clone();
        let content = format!("#!/usr/bin/env bash\n# user line\n{hist}\necho after\n");
        let (out, action) =
            ensure_block_in_content(&content, GateKind::Verify, "git push --no-verify");
        assert_eq!(action, EnsureAction::Refreshed);
        assert!(out.contains("# user line"));
        assert!(out.contains("echo after"));
        assert!(out.contains("# ledgerful-verify-gate:v4"));
        assert!(!out.contains("# ledgerful-verify-gate: fast scoped"));
    }

    #[test]
    fn ensure_skips_unknown() {
        let custom = "\
#!/usr/bin/env bash
# ledgerful-verify-gate: custom
if command -v ledgerful &>/dev/null; then
    if ! ledgerful verify; then
        exit 1
    fi
fi
";
        let (out, action) =
            ensure_block_in_content(custom, GateKind::Verify, "git push --no-verify");
        assert!(matches!(action, EnsureAction::SkippedUnknown { .. }));
        assert_eq!(out, custom);
    }

    #[test]
    fn ensure_already_current_noop() {
        let body = verify_gate_block("git push --no-verify");
        let content = format!("#!/usr/bin/env bash\n{body}");
        let (out, action) =
            ensure_block_in_content(&content, GateKind::Verify, "git push --no-verify");
        assert_eq!(action, EnsureAction::AlreadyCurrent);
        assert_eq!(out, content);
    }

    #[test]
    fn extract_marker_block_finds_nested_fi() {
        let body = verify_gate_block("git push --no-verify");
        let content = format!("#!/bin/bash\n{body}\necho x\n");
        let MarkerExtract::Found { start, end, block } =
            extract_marker_block(&content, GateKind::Verify)
        else {
            panic!("expected Found block");
        };
        assert!(block.contains("ledgerful verify --scope fast"));
        assert!(
            content[start..end].contains("fi\nfi") || content[start..end].contains("fi\r\nfi") || {
                // Count fi lines
                block.lines().filter(|l| l.trim() == "fi").count() == 2
            }
        );
        assert!(!block.contains("echo x"));
    }

    #[test]
    fn extract_and_ensure_crlf_body_classifies_current() {
        // Windows hook files often use CRLF; offsets must advance by 2.
        let body = verify_gate_block("git push --no-verify");
        let lf = format!("#!/usr/bin/env bash\n{body}");
        let crlf = lf.replace('\n', "\r\n");
        let MarkerExtract::Found { block, .. } = extract_marker_block(&crlf, GateKind::Verify)
        else {
            panic!("CRLF extract must find block");
        };
        assert_eq!(
            classify_block(GateKind::Verify, &block, "git push --no-verify"),
            TemplateClass::Current
        );
        let (out, action) =
            ensure_block_in_content(&crlf, GateKind::Verify, "git push --no-verify");
        assert_eq!(action, EnsureAction::AlreadyCurrent);
        assert_eq!(out, crlf);
    }

    #[test]
    fn extract_and_ensure_crlf_stale_refreshes() {
        let hist = historical_verify_gate_bodies("git push --no-verify")[0].clone();
        let lf = format!("#!/usr/bin/env bash\n{hist}\necho after\n");
        let crlf = lf.replace('\n', "\r\n");
        let (out, action) =
            ensure_block_in_content(&crlf, GateKind::Verify, "git push --no-verify");
        assert_eq!(action, EnsureAction::Refreshed);
        assert!(out.contains("# ledgerful-verify-gate:v4"));
        assert!(out.contains("echo after"));
        assert!(!out.contains("# ledgerful-verify-gate: fast scoped"));
    }

    #[test]
    fn unparseable_boundary_surfaces_skip_not_marker_absent() {
        // Marker present, no matching `fi` — must not look like MarkerAbsent.
        let broken = "\
#!/usr/bin/env bash
# ledgerful-verify-gate:v2 broken open block
if command -v ledgerful &>/dev/null; then
    if ! ledgerful verify --scope fast; then
        exit 1
";
        let (out, action) =
            ensure_block_in_content(broken, GateKind::Verify, "git push --no-verify");
        assert_eq!(out, broken);
        match action {
            EnsureAction::SkippedUnparseable { reason, snippet } => {
                assert!(
                    reason.contains("unrecognised block boundary"),
                    "reason={reason}"
                );
                assert!(
                    snippet.contains("# ledgerful-verify-gate:v4"),
                    "recommended snippet must include current stamp"
                );
                assert!(snippet.contains("ledgerful verify --scope fast"));
            }
            other => panic!("expected SkippedUnparseable, got {other:?}"),
        }
        // extract API also surfaces Unparseable (not Absent).
        assert!(matches!(
            extract_marker_block(broken, GateKind::Verify),
            MarkerExtract::Unparseable { .. }
        ));
    }

    #[test]
    fn refresh_reports_unparseable_boundary() {
        let tmp = tempfile::tempdir().unwrap();
        let root = Utf8PathBuf::from_path_buf(tmp.path().to_path_buf()).unwrap();
        fs::create_dir_all(root.join(".git").join("hooks")).unwrap();
        let hook = root.join(".git").join("hooks").join("pre-push");
        let broken = "\
#!/usr/bin/env bash
# ledgerful-verify-gate:v2 broken
if command -v ledgerful &>/dev/null; then
    ledgerful verify --scope fast
";
        fs::write(&hook, broken).unwrap();
        let report = refresh_product_templates_at(&root, false).unwrap();
        assert!(
            report.skipped_unknown.iter().any(|(label, reason)| {
                label.contains("verify-gate")
                    && reason.contains("unrecognised block boundary")
                    && reason.contains("Recommended snippet")
            }),
            "skipped_unknown={:?}",
            report.skipped_unknown
        );
        // File must remain unchanged (no partial rewrite).
        assert_eq!(fs::read_to_string(&hook).unwrap(), broken);
    }

    #[test]
    fn refresh_stale_then_idempotent() {
        let tmp = tempfile::tempdir().unwrap();
        let root = Utf8PathBuf::from_path_buf(tmp.path().to_path_buf()).unwrap();
        fs::create_dir_all(root.join(".git").join("hooks")).unwrap();
        let hook = root.join(".git").join("hooks").join("pre-push");
        let hist = historical_verify_gate_bodies("git push --no-verify")[0].clone();
        let ledger = historical_ledger_gate_bodies("git push --no-verify")[0].clone();
        fs::write(&hook, format!("#!/usr/bin/env bash\n{ledger}\n{hist}\n")).unwrap();

        let r1 = refresh_product_templates_at(&root, false).unwrap();
        assert!(
            r1.refreshed.iter().any(|l| l.contains("verify-gate")),
            "refreshed={:?}",
            r1.refreshed
        );
        let after = fs::read_to_string(&hook).unwrap();
        assert!(after.contains("# ledgerful-verify-gate:v4"));
        assert!(after.contains("# ledgerful-ledger-gate:v4"));

        let r2 = refresh_product_templates_at(&root, false).unwrap();
        assert!(r2.refreshed.is_empty(), "second apply should no-op");
        assert!(!r2.already_current.is_empty());
    }

    #[test]
    fn refresh_refuses_husky() {
        let tmp = tempfile::tempdir().unwrap();
        let root = Utf8PathBuf::from_path_buf(tmp.path().to_path_buf()).unwrap();
        fs::create_dir_all(root.join(".husky")).unwrap();
        fs::create_dir_all(root.join(".git").join("hooks")).unwrap();
        let r = refresh_product_templates_at(&root, false).unwrap();
        assert!(r.refused.as_ref().unwrap().contains("husky"));
    }

    /// Nested husky via core.hooksPath (CrawlX shape) must refuse rewrite (P2-003).
    #[test]
    fn refresh_refuses_nested_husky_via_hooks_path() {
        let tmp = tempfile::tempdir().unwrap();
        let root = Utf8PathBuf::from_path_buf(tmp.path().to_path_buf()).unwrap();
        let husky_hooks = root.join("apps").join("api").join(".husky").join("_");
        fs::create_dir_all(&husky_hooks).unwrap();
        let hist = historical_verify_gate_bodies("git push --no-verify")[0].clone();
        let before = format!("#!/usr/bin/env bash\n{hist}\n");
        fs::write(husky_hooks.join("pre-push"), &before).unwrap();
        fs::create_dir_all(root.join(".git")).unwrap();
        fs::write(
            root.join(".git").join("config"),
            "[core]\n\thooksPath = apps/api/.husky/_\n",
        )
        .unwrap();

        let r = refresh_product_templates_at(&root, false).unwrap();
        assert!(
            r.refused.as_ref().is_some_and(|s| s.contains("husky")),
            "nested husky must be refused: {:?}",
            r
        );
        assert!(r.refreshed.is_empty());
        let after = fs::read_to_string(husky_hooks.join("pre-push")).unwrap();
        assert_eq!(after, before, "nested husky hook must be byte-identical");
    }

    #[test]
    fn stale_findings_warn_gate_not_block() {
        use crate::commands::doctor::{DoctorCategory, DoctorSeverity, ready_for_publish};

        let tmp = tempfile::tempdir().unwrap();
        let root = Utf8PathBuf::from_path_buf(tmp.path().to_path_buf()).unwrap();
        fs::create_dir_all(root.join(".git").join("hooks")).unwrap();
        let hook = root.join(".git").join("hooks").join("pre-push");
        let hist = historical_verify_gate_bodies("git push --no-verify")[0].clone();
        fs::write(&hook, format!("#!/usr/bin/env bash\n{hist}\n")).unwrap();

        let findings = hook_template_stale_findings(&root);
        assert_eq!(findings.len(), 1);
        assert_eq!(findings[0].code, "hook-template-stale");
        assert_eq!(findings[0].severity, DoctorSeverity::Warn);
        assert_eq!(findings[0].category, DoctorCategory::Gate);
        assert!(
            findings[0]
                .message
                .contains("ledgerful doctor --apply-hook-refresh")
        );
        assert!(ready_for_publish(&findings));
    }

    #[test]
    fn dry_run_does_not_write() {
        let tmp = tempfile::tempdir().unwrap();
        let root = Utf8PathBuf::from_path_buf(tmp.path().to_path_buf()).unwrap();
        fs::create_dir_all(root.join(".git").join("hooks")).unwrap();
        let hook = root.join(".git").join("hooks").join("pre-push");
        let hist = historical_verify_gate_bodies("git push --no-verify")[0].clone();
        let before = format!("#!/usr/bin/env bash\n{hist}\n");
        fs::write(&hook, &before).unwrap();

        let r = refresh_product_templates_at(&root, true).unwrap();
        assert!(r.dry_run);
        assert!(!r.refreshed.is_empty());
        let after = fs::read_to_string(&hook).unwrap();
        assert_eq!(after, before);
    }

    /// 0206-A1: ensure rewrites a living legacy marker before the current
    /// `kind.marker()` check so append-if-absent does not add a second pair.
    #[test]
    fn ensure_rewrites_legacy_verify_before_marker_check() {
        let tmp = tempfile::tempdir().unwrap();
        let path = Utf8PathBuf::from_path_buf(tmp.path().join("pre-push")).unwrap();
        let brand = crate::commands::hook_repair::LEGACY_BINARY;
        let content = format!(
            r#"#!/usr/bin/env bash

# ledgerful-ledger-gate: auto-installed by `ledgerful init`
if command -v ledgerful &>/dev/null; then
    if ! ledgerful ledger status --compact --exit-code --verify-signatures; then
        echo "[Ledgerful] Blocked by ledger state."
        echo "[Ledgerful] Fix the issues or bypass with: git push --no-verify"
        exit 1
    fi
fi

# {brand}-verify-gate: fast scoped verification (pre-push only)
if command -v ledgerful &>/dev/null; then
    if ! ledgerful verify --scope fast 2>/dev/null; then
        echo ""
        echo "  Pre-push quality gate FAILED (ledgerful verify --scope fast)."
        echo "  Fix the above errors before pushing."
        echo ""
        echo "  Bypass (not recommended): git push --no-verify"
        exit 1
    fi
fi
"#
        );
        fs::write(&path, content).unwrap();

        let _ = ensure_gate_on_hook_file(&path, GateKind::Verify, "git push --no-verify", true)
            .unwrap();
        let after = fs::read_to_string(path.as_std_path()).unwrap();
        assert_eq!(
            after.matches("# ledgerful-ledger-gate").count(),
            1,
            "ledger must not be duplicated:\n{after}"
        );
        assert_eq!(
            after.matches("# ledgerful-verify-gate").count(),
            1,
            "verify must be rewritten not appended:\n{after}"
        );
        assert!(
            !after.contains(&format!("# {brand}-")),
            "legacy markers must be gone:\n{after}"
        );
    }

    #[test]
    fn preview_noop_does_not_hide_already_current() {
        let mut report = HookTemplateRefreshReport::empty(true);
        report.already_current.push("pre-push:verify-gate".into());
        report.hooks_dir = Some(".git/hooks".into());
        let text = format_hook_refresh_preview(&report);
        assert!(text.contains("Already current: 1"), "{text}");
        assert!(
            text.contains("pre-push:verify-gate (.git/hooks/pre-push)"),
            "{text}"
        );
        assert!(
            !text.contains("No product hook templates to refresh"),
            "{text}"
        );
        assert!(
            text.contains("Dry-run completed. No hook files were modified."),
            "{text}"
        );
    }

    #[test]
    fn preview_short_reason_strips_snippet() {
        assert_eq!(
            short_refresh_reason(
                "unrecognised block boundary or customised body; not rewritten. Snippet:\nfoo"
            ),
            "unrecognised block boundary or customised body; not rewritten."
        );
        assert_eq!(
            short_refresh_reason("broken marker; not rewritten. Recommended snippet:\nbar"),
            "broken marker; not rewritten."
        );
    }

    #[allow(non_snake_case)]
    #[test]
    fn repo_relative_slash_rejects_text_prefix_without_separator() {
        assert_eq!(
            repo_relative_slash(
                Utf8Path::new("/tmp/proj"),
                Utf8Path::new("/tmp/proj-main/.git/hooks")
            )
            .as_deref(),
            Some(".git/hooks")
        );
        assert_eq!(
            repo_relative_slash(
                Utf8Path::new("/tmp/proj"),
                Utf8Path::new("/tmp/proj-main/custom_hooks")
            ),
            None
        );
        assert_eq!(
            repo_relative_slash(
                Utf8Path::new(r"C:\work\proj"),
                Utf8Path::new(r"C:\work\proj-main\.git\hooks")
            )
            .as_deref(),
            Some(".git/hooks")
        );
        assert_eq!(
            repo_relative_slash(
                Utf8Path::new("/tmp/proj/"),
                Utf8Path::new("/tmp/proj/.git/hooks")
            )
            .as_deref(),
            Some(".git/hooks")
        );
        assert_eq!(
            repo_relative_slash(Utf8Path::new("/tmp/proj"), Utf8Path::new("/tmp/proj")),
            None
        );
        let from_root = repo_relative_slash(
            Utf8Path::new("/"),
            Utf8Path::new("/tmp/proj-main/.git/hooks"),
        );
        assert_ne!(
            from_root.as_deref(),
            Some("-main/.git/hooks"),
            "filesystem root must not leak a prefix remainder: {from_root:?}"
        );
        assert_eq!(
            repo_relative_slash(
                Utf8Path::new("/tmp/proj"),
                Utf8Path::new("/tmp/proj/.husky/_")
            )
            .as_deref(),
            Some(".husky/_")
        );
        assert_eq!(
            repo_relative_slash(
                Utf8Path::new(r"C:\work\proj"),
                Utf8Path::new("C:/work/proj/.husky/_")
            )
            .as_deref(),
            Some(".husky/_")
        );
    }

    #[allow(non_snake_case)]
    #[test]
    fn hook_refresh_preview__prefix_collision_hooks_dir__never_emits_dash_main() {
        let dir = repo_relative_slash(
            Utf8Path::new("/tmp/proj"),
            Utf8Path::new("/tmp/proj-main/.git/hooks"),
        );
        assert_eq!(dir.as_deref(), Some(".git/hooks"));
        let mut report = HookTemplateRefreshReport::empty(true);
        report.hooks_dir = dir;
        report.refreshed.push("pre-push:verify-gate".into());
        let human = format_hook_refresh_preview(&report);
        assert!(
            !human.contains("-main/"),
            "human preview leaked prefix remainder: {human}"
        );
        assert!(
            human.contains("pre-push:verify-gate (.git/hooks/pre-push)"),
            "{human}"
        );
        let pretty = hook_refresh_preview_json(&report).expect("json");
        assert!(
            !pretty.contains("-main/"),
            "JSON preview leaked prefix remainder: {pretty}"
        );
        let v: serde_json::Value = serde_json::from_str(pretty.trim()).expect("parse");
        assert_eq!(v["hooksDir"], ".git/hooks");
        assert_eq!(v["wouldRefresh"][0]["path"], ".git/hooks/pre-push");
        assert!(v["wouldRefresh"][0]["path"].is_string());
    }

    #[test]
    fn repo_relative_slash_maps_commondir_and_omits_empty() {
        assert_eq!(
            repo_relative_slash(
                Utf8Path::new("C:/work/linked"),
                Utf8Path::new("C:/work/main/.git/hooks")
            )
            .as_deref(),
            Some(".git/hooks")
        );
        assert_eq!(
            repo_relative_slash(Utf8Path::new("/tmp/repo"), Utf8Path::new("/tmp/repo")),
            None
        );
        assert_eq!(
            repo_relative_slash(
                Utf8Path::new("/tmp/repo"),
                Utf8Path::new("/tmp/repo/.git/hooks")
            )
            .as_deref(),
            Some(".git/hooks")
        );
    }

    #[test]
    fn preview_json_omits_ok_and_uses_forward_slashes() {
        let mut report = HookTemplateRefreshReport::empty(true);
        report.refreshed.push("pre-push:verify-gate".into());
        report.hooks_dir = Some(".git/hooks".into());
        let pretty = hook_refresh_preview_json(&report).expect("json");
        assert!(pretty.ends_with('\n'), "{pretty:?}");
        let v: serde_json::Value = serde_json::from_str(pretty.trim()).expect("parse");
        assert_eq!(v["schemaVersion"], 1);
        assert_eq!(v["kind"], "hookRefreshPreview");
        assert_eq!(v["executed"], false);
        assert_eq!(v["dryRun"], true);
        assert!(v.get("ok").is_none(), "{v}");
        assert!(v.get("emptyDiagnostics").is_none(), "{v}");
        assert!(v.get("findings").is_none(), "{v}");
        assert!(v.get("summary").is_none(), "{v}");
        assert_eq!(v["wouldRefresh"][0]["path"], ".git/hooks/pre-push");
        assert_eq!(v["hooksDir"], ".git/hooks");
        let dumped = serde_json::to_string(&v).expect("dump");
        assert!(!dumped.contains('\\'), "backslash leak: {dumped}");
        let mut empty_dir = HookTemplateRefreshReport::empty(true);
        empty_dir
            .already_current
            .push("pre-push:verify-gate".into());
        let omitted = hook_refresh_preview_json(&empty_dir).expect("json");
        let omitted_v: serde_json::Value = serde_json::from_str(omitted.trim()).expect("parse");
        assert!(
            omitted_v.get("hooksDir").is_none(),
            "empty hooksDir must be omitted: {omitted_v}"
        );
        assert_eq!(omitted_v["alreadyCurrent"][0]["path"], "pre-push");
    }

    #[test]
    fn preview_warn_then_noop_when_only_discovery_notes() {
        let mut report = HookTemplateRefreshReport::empty(true);
        report
            .discovery_notes
            .push("hooks directory '.git/hooks' does not exist or is not a directory".into());
        let text = format_hook_refresh_preview(&report);
        assert!(text.starts_with("WARN: "), "{text}");
        assert!(
            text.contains("No product hook templates to refresh"),
            "{text}"
        );
        assert!(
            text.contains("Dry-run completed. No hook files were modified."),
            "{text}"
        );
    }

    fn hooks_fixture() -> (tempfile::TempDir, Utf8PathBuf, Utf8PathBuf) {
        let tmp = tempfile::tempdir().unwrap();
        let root = Utf8PathBuf::from_path_buf(tmp.path().to_path_buf()).unwrap();
        let hooks = root.join(".git").join("hooks");
        fs::create_dir_all(&hooks).unwrap();
        fs::write(
            hooks.join("post-commit"),
            format!("#!/usr/bin/env bash\n\n{}", post_commit_gate_block()),
        )
        .unwrap();
        (tmp, root, hooks)
    }

    #[test]
    fn post_merge_block_is_posix_and_current() {
        let block = post_merge_gate_block();
        assert!(!block.contains("&>"), "{block}");
        assert!(block.contains(r#"LEDGERFUL_POST_MERGE="post-merge:${1:-0}" ledgerful"#));
        let hook = format!("#!/bin/sh\n\n{block}echo after\n");
        let MarkerExtract::Found { block: found, .. } =
            extract_marker_block(&hook, GateKind::PostMerge)
        else {
            panic!("block not found in {hook}");
        };
        assert_eq!(
            classify_block(GateKind::PostMerge, &found, ""),
            TemplateClass::Current
        );
    }

    #[test]
    fn post_merge_block_goes_after_a_shell_shebang() {
        let block = "BLOCK\n";
        for (before, after) in [
            (
                "#!/bin/sh\necho u\nexit 0\n",
                "#!/bin/sh\nBLOCK\necho u\nexit 0\n",
            ),
            (
                "#!/usr/bin/env bash\nexec x\n",
                "#!/usr/bin/env bash\nBLOCK\nexec x\n",
            ),
            ("#!/bin/zsh", "#!/bin/zsh\nBLOCK\n"),
            ("echo u\n", "BLOCK\necho u\n"),
            (
                "#!/bin/dash\r\necho u\r\n",
                "#!/bin/dash\r\nBLOCK\r\necho u\r\n",
            ),
        ] {
            assert_eq!(
                insert_post_merge_block(before, block).as_deref(),
                Ok(after),
                "{before:?}"
            );
        }
    }

    #[test]
    fn post_merge_block_leaves_other_scripts_alone() {
        for before in [
            "#!/usr/bin/env python3\nprint(1)\n",
            "#!/usr/bin/fish\necho u\n",
            "#!/bin/sh\nPATH=\"$HOME/bin:$PATH\"\n",
            "#!/bin/sh\n  export PATH=/x:$PATH; y\n",
            "#!/bin/sh\n''''exec python3 \"$0\"\n",
            "#!/bin/sh\n\":\" //# ; exec node \"$0\"\n",
        ] {
            assert!(
                insert_post_merge_block(before, "BLOCK\n").is_err(),
                "{before:?}"
            );
        }
    }

    #[test]
    fn refresh_adds_a_missing_post_merge_beside_post_commit() {
        let (_tmp, root, hooks) = hooks_fixture();
        assert!(
            hook_template_stale_findings(&root)
                .iter()
                .any(|f| f.message.contains(MISSING_POST_MERGE_LABEL))
        );

        let preview = refresh_product_templates_at(&root, true).unwrap();
        assert_eq!(preview.refreshed, [MISSING_POST_MERGE_LABEL]);
        assert!(!hooks.join("post-merge").exists());

        let applied = refresh_product_templates_at(&root, false).unwrap();
        assert_eq!(applied.refreshed, [MISSING_POST_MERGE_LABEL]);
        let written = fs::read_to_string(hooks.join("post-merge")).unwrap();
        assert!(written.starts_with("#!/bin/sh\n"), "{written}");

        let again = refresh_product_templates_at(&root, false).unwrap();
        assert!(again.refreshed.is_empty(), "{:?}", again.refreshed);
        assert!(hook_template_stale_findings(&root).is_empty());
    }

    #[test]
    fn refresh_skips_an_unreadable_post_merge() {
        let (_tmp, root, hooks) = hooks_fixture();
        let bytes: &[u8] = b"#!/bin/sh\n# caf\xe9\n";
        fs::write(hooks.join("post-merge"), bytes).unwrap();
        let report = refresh_product_templates_at(&root, false).unwrap();
        assert_eq!(report.skipped_unknown.len(), 1, "{report:?}");
        assert_eq!(report.already_current, ["post-commit:post-commit-gate"]);
        assert_eq!(fs::read(hooks.join("post-merge")).unwrap(), bytes);
    }

    #[cfg(unix)]
    #[test]
    fn refresh_does_not_write_through_a_link() {
        let (_tmp, root, hooks) = hooks_fixture();
        let shared = root.join("shared-hook");
        let link = hooks.join("post-merge");
        std::os::unix::fs::symlink(&shared, &link).unwrap();
        let dangling = refresh_product_templates_at(&root, false).unwrap();
        assert_eq!(dangling.skipped_unknown.len(), 1, "{dangling:?}");
        assert!(!shared.exists());

        fs::write(&shared, "#!/bin/sh\necho shared\n").unwrap();
        let report = refresh_product_templates_at(&root, false).unwrap();
        assert_eq!(report.skipped_unknown.len(), 1, "{report:?}");
        assert_eq!(
            fs::read_to_string(&shared).unwrap(),
            "#!/bin/sh\necho shared\n"
        );
    }

    #[test]
    fn no_missing_post_merge_finding_under_a_hook_manager() {
        let (_tmp, root, _hooks) = hooks_fixture();
        fs::create_dir_all(root.join(".husky")).unwrap();
        assert!(hook_template_stale_findings(&root).is_empty());
    }

    #[test]
    fn current_blocks_hold_nothing_that_dash_refuses() {
        for kind in [
            GateKind::Ledger,
            GateKind::Verify,
            GateKind::Intent,
            GateKind::PostCommit,
            GateKind::PostMerge,
        ] {
            let block = current_body(kind, "git push --no-verify");
            assert!(!block.contains("&>"), "{block}");
        }
    }

    #[test]
    fn the_last_bash_only_blocks_are_stale() {
        // Written out, not built by `bash_only_body`: these are installed bytes.
        for (kind, installed) in [
            (
                GateKind::Ledger,
                "# ledgerful-ledger-gate:v2 auto-installed by `ledgerful init`\nif command -v ledgerful &>/dev/null; then\n    if ! ledgerful ledger status --compact --exit-code --verify-signatures; then\n        echo \"[Ledgerful] Blocked by ledger state.\"\n        echo \"[Ledgerful] Resolve with:\"\n        echo \"[Ledgerful]   Pending tx:  ledgerful ledger commit <tx-id> --summary '...' --reason '...'\"\n        echo \"[Ledgerful]   Drift:       ledgerful ledger reconcile --all --reason '...'\"\n        echo \"[Ledgerful] Fix the issues or bypass with: git push --no-verify\"\n        exit 1\n    fi\nfi\n",
            ),
            (
                GateKind::Intent,
                "# ledgerful-intent-gate:v2 auto-installed by `ledgerful init`\nif command -v ledgerful &>/dev/null; then\n    ledgerful internal hook-commit-msg \"$1\"\nfi\n",
            ),
            (
                GateKind::PostCommit,
                "# ledgerful-post-commit-gate:v2 auto-installed by `ledgerful init`\nif command -v ledgerful &>/dev/null; then\n    ledgerful internal hook-post-commit \"$@\"\nfi\n",
            ),
            (
                GateKind::Verify,
                "# ledgerful-verify-gate:v3 fast scoped verification (pre-push only)\nif command -v ledgerful &>/dev/null; then\n    if ! LEDGERFUL_PRE_PUSH=\"$1\" ledgerful verify --scope fast; then\n        echo \"[Ledgerful] Push blocked by verification failure.\"\n        echo \"[Ledgerful] Fix the issues or bypass with: git push --no-verify\"\n        exit 1\n    fi\nfi\n",
            ),
        ] {
            assert_eq!(
                classify_block(kind, installed, "git push --no-verify"),
                TemplateClass::Stale,
                "{installed}"
            );
        }
    }

    #[test]
    fn stale_finding_leaves_out_bash_only_blocks_that_bash_runs() {
        let tmp = tempfile::tempdir().unwrap();
        let root = Utf8PathBuf::from_path_buf(tmp.path().to_path_buf()).unwrap();
        fs::create_dir_all(root.join(".git").join("hooks")).unwrap();
        let hook = root.join(".git").join("hooks").join("pre-push");
        let bypass = "git push --no-verify";
        let last = [GateKind::Ledger, GateKind::Verify]
            .map(|kind| bash_only_body(kind, bypass).unwrap())
            .join("\n");
        let older = historical_verify_gate_bodies(bypass)[1].clone();
        for (shebang, blocks, reported) in [
            ("#!/usr/bin/env bash\n", &last, false),
            ("#!/bin/bash\n", &last, false),
            ("#!/bin/sh\n", &last, true),
            ("#!/usr/bin/env zsh\n", &last, true),
            ("", &last, true),
            ("#!/usr/bin/env bash\n", &older, true),
        ] {
            fs::write(&hook, format!("{shebang}{blocks}")).unwrap();
            let findings = hook_template_stale_findings(&root);
            assert_eq!(!findings.is_empty(), reported, "{shebang:?} {blocks}");
        }

        // Refresh replaces them also where doctor is silent.
        fs::write(&hook, format!("#!/usr/bin/env bash\n{last}")).unwrap();
        let report = refresh_product_templates_at(&root, false).unwrap();
        assert_eq!(
            report.refreshed,
            ["pre-push:ledger-gate", "pre-push:verify-gate"]
        );
    }

    #[test]
    fn shell_blocks_go_only_into_shell_scripts() {
        for yes in [
            "#!/bin/sh\n",
            "#!/usr/bin/env -S bash -e\n",
            "#!/bin/dash\r\n",
            "#!/bin/zsh\n",
            "echo u\n",
            "",
        ] {
            assert!(takes_shell_block(yes), "{yes:?}");
        }
        for no in [
            "#!/usr/bin/env python3\n",
            "#!/usr/bin/env node\n",
            "#!/usr/bin/fish\n",
            "#!/bin/sh\n''''exec python3 \"$0\"\n",
        ] {
            assert!(!takes_shell_block(no), "{no:?}");
        }
    }
}
