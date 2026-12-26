pub fn truncate_chars(value: &str, max_chars: usize) -> String {
    value.chars().take(max_chars).collect()
}

/// Normalize a commit message the way git's `commit.cleanup=whitespace` does,
/// so the hash computed before the commit object is written (in the commit-msg
/// hook) matches the hash computed after (in the post-commit hook via
/// `git log -1 --format=%B`).
///
/// Git's whitespace cleanup:
///   1. Strip trailing whitespace from each line.
///   2. Collapse runs of 2+ consecutive blank lines into a single blank line.
///   3. Trim leading and trailing blank lines.
///
/// We also cut at the scissors line and strip comment lines. In the editor flow
/// the commit-msg hook gets both, and Git removes them after it. This is called
/// on both sides, so it must be idempotent.
///
/// This form is for the default comment string. A comparison of a commit with a
/// sidecar uses the configured one, see `hook_sidecar::message_hash`.
pub fn clean_commit_msg(msg: &str) -> String {
    clean_commit_msg_with(msg, "#")
}

/// The message without Git's scissors line and everything below it.
pub fn cut_at_scissors<'a>(msg: &'a str, comment: &str) -> &'a str {
    let scissors = format!("{comment} ------------------------ >8 ------------------------");
    let mut end = 0;
    for line in msg.split_inclusive('\n') {
        if line.trim_end_matches(['\r', '\n']) == scissors {
            return &msg[..end];
        }
        end += line.len();
    }
    msg
}

/// The message a person left in an editor: without the scissors part and
/// without the help text that Git puts at the end. With the default cleanup Git
/// drops all comment lines too.
pub fn without_git_template<'a>(msg: &'a str, comment: &str) -> &'a str {
    let mut rest = cut_at_scissors(msg, comment).trim_end();
    while !rest.is_empty() {
        let (before, last) = rest.rsplit_once('\n').unwrap_or(("", rest));
        if !last.starts_with(comment) {
            break;
        }
        rest = before.trim_end();
    }
    rest
}

/// [`clean_commit_msg`] for a repository whose comment string is `comment`,
/// which must not be empty. `#` lines are dropped as well.
pub fn clean_commit_msg_with(msg: &str, comment: &str) -> String {
    let lines: Vec<String> = cut_at_scissors(msg, comment)
        .lines()
        .filter(|line| !line.trim_start().starts_with('#') && !line.starts_with(comment))
        .map(|line| line.trim_end().to_string())
        .collect();

    // Collapse runs of 2+ blank lines into one.
    let mut result = Vec::with_capacity(lines.len());
    let mut prev_blank = false;
    for line in &lines {
        let is_blank = line.is_empty();
        if is_blank && prev_blank {
            continue;
        }
        result.push(line.clone());
        prev_blank = is_blank;
    }

    // Trim leading/trailing blank lines.
    while !result.is_empty() && result[0].is_empty() {
        result.remove(0);
    }
    while !result.is_empty() && result.last().map(|s| s.is_empty()).unwrap_or(false) {
        result.pop();
    }

    result.join("\n")
}

/// `text`, cut at a character boundary and ended with `...` when it has more than
/// `max` bytes. A plain byte slice panics inside a letter such as `é` (0789).
pub(crate) fn shorten(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_string();
    }
    let end = text.floor_char_boundary(max.saturating_sub(3));
    format!("{}...", &text[..end])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shorten_never_cuts_inside_a_letter() {
        for letter in ["a", "é", "漢", "🦀"] {
            for before in 0..8 {
                let text = format!("{}{}", "x".repeat(before), letter.repeat(60));
                for max in 0..=text.len() + 1 {
                    let short = shorten(&text, max);
                    if text.len() <= max {
                        assert_eq!(short, text);
                    } else {
                        let kept = short.strip_suffix("...").unwrap();
                        assert!(text.starts_with(kept));
                        assert!(short.len() <= max.max(3), "{max}: {}", short.len());
                    }
                }
            }
        }
    }

    #[test]
    fn clean_strips_comment_lines() {
        let msg = "# Please enter the commit message\nfeat: add function\n# Lines starting with # are removed";
        assert_eq!(clean_commit_msg(msg), "feat: add function");
    }

    #[test]
    fn clean_strips_trailing_whitespace() {
        let msg = "feat: add function   \n   body line  \n";
        assert_eq!(clean_commit_msg(msg), "feat: add function\n   body line");
    }

    #[test]
    fn clean_collapses_blank_line_runs() {
        let msg = "feat: add function\n\n\n\nbody text\n\n\n";
        assert_eq!(clean_commit_msg(msg), "feat: add function\n\nbody text");
    }

    #[test]
    fn clean_trims_leading_and_trailing_blanks() {
        let msg = "\n\nfeat: add function\nbody\n\n\n";
        assert_eq!(clean_commit_msg(msg), "feat: add function\nbody");
    }

    #[test]
    fn clean_preserves_single_blank_line() {
        let msg = "feat: add function\n\nbody text";
        assert_eq!(clean_commit_msg(msg), "feat: add function\n\nbody text");
    }

    #[test]
    fn clean_idempotent() {
        let msg = "feat: add function\n\n  body with trailing space   \n\n\n\n";
        let once = clean_commit_msg(msg);
        let twice = clean_commit_msg(&once);
        assert_eq!(once, twice, "clean_commit_msg must be idempotent");
    }

    #[test]
    fn clean_handles_llm_draft_with_double_blanks() {
        let pre_cleanup = "Adds a subtraction function and a new icon asset.\n\nThe change introduces a new mathematical operation (subtraction) to the library and updates the application's assets by adding a new icon, likely to represent the new functionality.\n\n  \n\nfeat: add sub and binary icon";
        let post_cleanup = "Adds a subtraction function and a new icon asset.\n\nThe change introduces a new mathematical operation (subtraction) to the library and updates the application's assets by adding a new icon, likely to represent the new functionality.\n\nfeat: add sub and binary icon";
        assert_eq!(
            clean_commit_msg(pre_cleanup),
            clean_commit_msg(post_cleanup)
        );
    }

    #[test]
    fn clean_cuts_at_the_scissors_line() {
        for comment in ["#", ";", "//"] {
            let msg = format!(
                "feat: x\n\nbody\n{comment} a comment\n\
                 {comment} ------------------------ >8 ------------------------\n\
                 diff --git a/a b/a\n+line\n"
            );
            let expected = "feat: x\n\nbody";
            assert_eq!(clean_commit_msg_with(&msg, comment), expected);
            let crlf = msg.replace('\n', "\r\n");
            assert_eq!(clean_commit_msg_with(&crlf, comment), expected);
        }
    }

    #[test]
    fn the_help_text_of_git_is_not_part_of_the_message() {
        let help = "\n# Please enter the commit message for your changes.\n#\n# Changes:\n#\tnew file: a\n#\n";
        assert_eq!(
            without_git_template(&format!("feat: x\n\nbody\n{help}"), "#"),
            "feat: x\n\nbody"
        );
        assert_eq!(
            without_git_template(&format!("feat: x\n{help}"), "#"),
            "feat: x"
        );
        assert_eq!(without_git_template(help, "#"), "");
        for kept in ["fix: x\n\n# heading\ntext", "fix: #12", ""] {
            assert_eq!(without_git_template(kept, "#"), kept);
        }
    }

    #[test]
    fn clean_keeps_a_message_that_only_mentions_scissors() {
        for msg in [
            "fix: the >8 marker\n\nbody",
            "fix: x\n\nsee # ------------------------ >8 ------------------------\nbody",
            "fix: x\n\n; ------------------------ >8 ------------------------\nbody",
        ] {
            assert_eq!(clean_commit_msg(msg), msg);
        }
    }

    #[test]
    fn clean_drops_the_configured_comment_lines_only() {
        let msg = "feat: x\n; dropped\n  ; kept, not at the start\n# dropped\nbody";
        assert_eq!(
            clean_commit_msg_with(msg, ";"),
            "feat: x\n  ; kept, not at the start\nbody"
        );
        assert_eq!(
            clean_commit_msg(msg),
            "feat: x\n; dropped\n  ; kept, not at the start\nbody"
        );
    }

    #[test]
    fn clean_empty_msg() {
        assert_eq!(clean_commit_msg(""), "");
        assert_eq!(clean_commit_msg("\n\n\n"), "");
    }
}
