use crate::output::table::{apply_table_style, resolve_table_style};
use comfy_table::{Cell, Table};
use owo_colors::{OwoColorize, Stream, Style};

/// Summary lines for a git scan: a working-tree scan reports CLEAN/DIRTY,
/// while a compared range reports the base ref and the number of changed files.
pub(crate) fn scan_summary_lines(
    is_clean: bool,
    change_count: usize,
    compared_with: Option<&str>,
) -> Vec<(&'static str, String)> {
    if let Some(base_ref) = compared_with {
        vec![
            ("Compared with:", base_ref.to_string()),
            ("Files changed:", change_count.to_string()),
        ]
    } else {
        vec![(
            "State:",
            if is_clean { "CLEAN" } else { "DIRTY" }.to_string(),
        )]
    }
}

pub(crate) fn scan_table_headers(compared_with: Option<&str>) -> Vec<&'static str> {
    if compared_with.is_some() {
        vec!["Action", "File Path"]
    } else {
        vec!["State", "Action", "File Path"]
    }
}

pub(crate) fn scan_table_state(
    is_staged: bool,
    compared_with: Option<&str>,
) -> Option<&'static str> {
    if compared_with.is_some() {
        None
    } else if is_staged {
        Some("Staged")
    } else {
        Some("Unstaged")
    }
}

pub fn print_scan_summary(snapshot: &crate::git::RepoSnapshot, compared_with: Option<&str>) {
    println!(
        "\n{}",
        "Ledgerful Git Scan Summary"
            .if_supports_color(Stream::Stdout, |s| s.style(Style::new().bold().underline()))
    );
    println!(
        "{:<15} {}",
        "Branch:".if_supports_color(Stream::Stdout, |s| s.bold()),
        snapshot.branch_name.as_deref().unwrap_or("unknown")
    );
    println!(
        "{:<15} {}",
        "HEAD:".if_supports_color(Stream::Stdout, |s| s.bold()),
        snapshot.head_hash.as_deref().unwrap_or("unknown")
    );

    for (label, value) in
        scan_summary_lines(snapshot.is_clean, snapshot.changes.len(), compared_with)
    {
        // Pad the styled label itself: escape codes in a plain string would count as width.
        let label_text = label.if_supports_color(Stream::Stdout, |s| s.bold());
        if label == "State:" {
            let value_text = if snapshot.is_clean {
                value
                    .as_str()
                    .if_supports_color(Stream::Stdout, |s| s.green())
                    .to_string()
            } else {
                value
                    .as_str()
                    .if_supports_color(Stream::Stdout, |s| s.yellow())
                    .to_string()
            };
            println!("{:<15} {}", label_text, value_text);
        } else {
            println!("{:<15} {}", label_text, value);
        }
    }

    if !snapshot.changes.is_empty() {
        // Prefer shared state (linked worktrees). Non-git → Layout::new(cwd) for
        // ignore-pattern config only — no DB open. Resolve-after-discover fails closed.
        let layout = match crate::state::layout::get_layout_or_cwd_if_not_git() {
            Ok(l) => l,
            Err(_) => {
                // Rare: bad UTF-8 cwd. Use empty defaults without inventing state.
                let root = camino::Utf8PathBuf::from(".");
                crate::state::layout::Layout::new(root)
            }
        };
        let config = crate::config::load::load_config(&layout).unwrap_or_default();
        let ignore_set = if !config.watch.ignore_patterns.is_empty() {
            let mut builder = globset::GlobSetBuilder::new();
            for pattern in &config.watch.ignore_patterns {
                if let Ok(glob) = globset::Glob::new(pattern) {
                    builder.add(glob);
                }
            }
            builder.build().ok()
        } else {
            None
        };

        let mut table = Table::new();
        apply_table_style(&mut table, resolve_table_style());
        table.set_header(scan_table_headers(compared_with));

        for change in &snapshot.changes {
            let state = scan_table_state(change.is_staged, compared_with).map(|state| {
                if state == "Staged" {
                    state
                        .if_supports_color(Stream::Stdout, |s| s.green())
                        .to_string()
                } else {
                    state
                        .if_supports_color(Stream::Stdout, |s| s.dimmed())
                        .to_string()
                }
            });
            let action = match &change.change_type {
                crate::git::ChangeType::Added => "Added"
                    .if_supports_color(Stream::Stdout, |s| s.green())
                    .to_string(),
                crate::git::ChangeType::Modified => "Modified"
                    .if_supports_color(Stream::Stdout, |s| s.yellow())
                    .to_string(),
                crate::git::ChangeType::Deleted => "Deleted"
                    .if_supports_color(Stream::Stdout, |s| s.red())
                    .to_string(),
                crate::git::ChangeType::Renamed { old_path } => {
                    format!("Renamed ({})", old_path.display())
                        .if_supports_color(Stream::Stdout, |s| s.blue())
                        .to_string()
                }
            };

            let is_ignored = if let Some(ref set) = ignore_set {
                let path_str = change.path.to_string_lossy().replace('\\', "/");
                set.is_match(path_str)
            } else {
                false
            };

            let path_display = if is_ignored {
                format!("{} (ignored)", change.path.display())
                    .if_supports_color(Stream::Stdout, |s| s.dimmed())
                    .to_string()
            } else {
                change.path.display().to_string()
            };

            let mut row = Vec::new();
            if let Some(state) = state {
                row.push(Cell::new(state));
            }
            row.push(Cell::new(action));
            row.push(Cell::new(path_display));
            table.add_row(row);
        }
        println!("{table}");
    }
}
