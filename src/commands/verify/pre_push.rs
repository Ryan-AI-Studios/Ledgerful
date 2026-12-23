//! 0721: what the pre-push hook checks when `[verify] pre_push = "committed"`.
//!
//! Git writes one line per pushed ref to the hook:
//! `<local ref> <local oid> <remote ref> <remote oid>`.

use std::io::{IsTerminal, Read};
use std::path::Path;

use miette::Result;

use crate::commands::scan::resolve_commit_oid;

/// Far more than a real push writes.
const INPUT_LIMIT: u64 = 1024 * 1024;
const FALLBACK: &str = "Running the check of uncommitted changes only.";
const NO_REF_LINES: &str =
    "Git passed no ref lines: nothing new is pushed, or another hook has read them.";
/// The last line of a passing run that left pushed work out.
const UNCHECKED_LINE: &str = "[Ledgerful] Not everything that is pushed was checked, see above.";
/// Without ref lines it is not known whether anything new was pushed.
const MAYBE_UNCHECKED_LINE: &str =
    "[Ledgerful] If something new was pushed, it was not checked, see above.";

/// A commit to compare with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Base {
    /// What Git resolves.
    pub(super) rev: String,
    /// What the output and the saved run call it.
    pub(super) name: String,
}

/// What the ref lines leave to check.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct PushedWork {
    pub(super) bases: Vec<Base>,
    /// What a passing run ends with when pushed work may not be checked.
    pub(super) last_line: Option<&'static str>,
}

#[derive(Debug, PartialEq, Eq)]
struct RefLine<'a> {
    local_ref: &'a str,
    local_oid: &'a str,
    remote_ref: &'a str,
    remote_oid: &'a str,
}

#[derive(Debug, Default, PartialEq, Eq)]
struct Choice {
    /// No base twice.
    bases: Vec<Base>,
    /// Pushed refs that are not checked, and why.
    notes: Vec<String>,
}

/// The bases of the pushed branches, from the ref lines on standard input.
/// Empty when there is nothing to compare; the output then says why.
pub(super) fn bases_for_push(repo_root: &Path, remote: &str) -> PushedWork {
    let read = read_choice(repo_root, remote);
    match &read {
        Ok(choice) => {
            for note in &choice.notes {
                println!("[Ledgerful] {note}");
            }
            if choice.bases.is_empty() {
                println!("[Ledgerful] No pushed branch can be compared. {FALLBACK}");
            }
        }
        Err(why) => println!("[Ledgerful] {why} {FALLBACK}"),
    }
    pushed_work(read)
}

/// No ref lines can mean that nothing new is pushed or that another hook read
/// them, so that case has its own wording.
fn pushed_work(read: Result<Choice, &'static str>) -> PushedWork {
    match read {
        Ok(choice) => PushedWork {
            last_line: (!choice.notes.is_empty()).then_some(UNCHECKED_LINE),
            bases: choice.bases,
        },
        Err(why) => PushedWork {
            bases: Vec::new(),
            last_line: Some(if why == NO_REF_LINES {
                MAYBE_UNCHECKED_LINE
            } else {
                UNCHECKED_LINE
            }),
        },
    }
}

/// One base for all, so that nothing is checked twice.
pub(super) fn common_base(repo_root: &Path, bases: &[Base]) -> Result<Base> {
    if let [only] = bases {
        return Ok(only.clone());
    }
    let no_common = || miette::miette!("the pushed branches have no common base");
    let output = crate::git::git_command()?
        .args(["merge-base", "--octopus"])
        .args(bases.iter().map(|base| base.rev.as_str()))
        .current_dir(repo_root)
        .output()
        .map_err(|e| miette::miette!("Failed to run git merge-base: {e}"))?;
    if !output.status.success() {
        return Err(no_common());
    }
    let rev = String::from_utf8_lossy(&output.stdout)
        .lines()
        .next()
        .map(|line| line.trim().to_string())
        .filter(|line| is_oid(line))
        .ok_or_else(no_common)?;
    Ok(Base {
        name: short(&rev),
        rev,
    })
}

/// The quick check could not check the pushed work. Only `gate.mode = enforce`
/// stops the push.
pub(super) fn refused(enforce: bool, reason: &str) -> Result<()> {
    println!("[Ledgerful] Nothing was verified: {reason}");
    println!("[Ledgerful] Check the work with `ledgerful verify --scope full`.");
    if enforce {
        return Err(miette::miette!(
            "Nothing was verified, and gate.mode is enforce"
        ));
    }
    println!("[Ledgerful] The push is not blocked (gate.mode is not enforce).");
    Ok(())
}

fn read_choice(repo_root: &Path, remote: &str) -> Result<Choice, &'static str> {
    let input = read_input()?;
    let lines = parse(&input)?;
    let head =
        resolve_commit_oid(repo_root, "HEAD").map_err(|_| "The checked out commit is unknown.")?;
    let has_commit = |oid: &str| resolve_commit_oid(repo_root, oid).is_ok();
    Ok(choose(
        &lines,
        &head,
        has_commit,
        default_branch(repo_root, remote).as_ref(),
    ))
}

fn read_input() -> Result<String, &'static str> {
    let stdin = std::io::stdin();
    if stdin.is_terminal() {
        return Err("Standard input is a terminal, not the ref lines of Git.");
    }
    let mut input = Vec::new();
    stdin
        .lock()
        .take(INPUT_LIMIT + 1)
        .read_to_end(&mut input)
        .map_err(|_| "The ref lines of Git could not be read.")?;
    if input.len() as u64 > INPUT_LIMIT {
        return Err("Git passed too many ref lines.");
    }
    String::from_utf8(input).map_err(|_| "A ref line from Git is not valid UTF-8.")
}

fn parse(input: &str) -> Result<Vec<RefLine<'_>>, &'static str> {
    if input.trim().is_empty() {
        return Err(NO_REF_LINES);
    }
    input
        .lines()
        .map(|line| parse_line(line).ok_or("A ref line from Git could not be understood."))
        .collect()
}

/// Read from the right: a local ref such as `HEAD@{1 day ago}` holds spaces.
fn parse_line(line: &str) -> Option<RefLine<'_>> {
    let mut fields = line.rsplitn(4, ' ');
    let remote_oid = fields.next()?;
    let remote_ref = fields.next()?;
    let local_oid = fields.next()?;
    let local_ref = fields.next()?;
    let understood = is_oid(local_oid)
        && is_oid(remote_oid)
        && remote_ref.starts_with("refs/")
        && !local_ref.is_empty();
    understood.then_some(RefLine {
        local_ref,
        local_oid,
        remote_ref,
        remote_oid,
    })
}

fn is_oid(text: &str) -> bool {
    matches!(text.len(), 40 | 64) && text.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Git writes zeros for a side that does not exist.
fn is_zero(oid: &str) -> bool {
    oid.bytes().all(|b| b == b'0')
}

fn short(oid: &str) -> String {
    oid.get(..12).unwrap_or(oid).to_string()
}

/// The default branch of the remote. `remote` can be a URL or empty; neither
/// has one here.
fn default_branch(repo_root: &Path, remote: &str) -> Option<Base> {
    if remote.is_empty() {
        return None;
    }
    ["HEAD", "main", "master"].iter().find_map(|branch| {
        let rev = format!("refs/remotes/{remote}/{branch}");
        resolve_commit_oid(repo_root, &rev).ok()?;
        Some(Base {
            rev,
            name: format!("{remote}/{branch}"),
        })
    })
}

fn choose(
    lines: &[RefLine<'_>],
    head: &str,
    has_commit: impl Fn(&str) -> bool,
    default_branch: Option<&Base>,
) -> Choice {
    let mut choice = Choice::default();
    let mut tags = Vec::new();
    for line in lines {
        // A deletion pushes no work.
        if is_zero(line.local_oid) {
            continue;
        }
        if line.remote_ref.starts_with("refs/tags/") {
            tags.push(line);
            continue;
        }
        if line.local_oid != head {
            choice.notes.push(format!(
                "Not checked: {} is not the commit checked out, so the files on disk are not what is pushed.",
                line.local_ref
            ));
            continue;
        }
        let known = !is_zero(line.remote_oid) && has_commit(line.remote_oid);
        let base = if known {
            Base {
                rev: line.remote_oid.to_string(),
                name: short(line.remote_oid),
            }
        } else if let Some(default_branch) = default_branch {
            default_branch.clone()
        } else {
            choice.notes.push(format!(
                "Not checked: {}: the remote has no default branch here to compare with.",
                line.local_ref
            ));
            continue;
        };
        if !choice.bases.contains(&base) {
            choice.bases.push(base);
        }
    }
    // A tag is covered only when it names the commit of a compared branch. An
    // annotated tag has its own object name, so it is always named.
    let compared = !choice.bases.is_empty();
    for tag in tags {
        if !(compared && tag.local_oid == head) {
            choice
                .notes
                .push(format!("Not checked: {} is a tag.", tag.remote_ref));
        }
    }
    choice
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEAD: &str = "1111111111111111111111111111111111111111";
    const OLD: &str = "2222222222222222222222222222222222222222";
    const OTHER: &str = "3333333333333333333333333333333333333333";
    const ZERO: &str = "0000000000000000000000000000000000000000";

    fn main_branch() -> Base {
        Base {
            rev: "refs/remotes/origin/main".to_string(),
            name: "origin/main".to_string(),
        }
    }

    fn old() -> Base {
        Base {
            rev: OLD.to_string(),
            name: "222222222222".to_string(),
        }
    }

    fn chosen(input: &str, default_branch: Option<&Base>) -> Choice {
        choose(
            &parse(input).expect("lines"),
            HEAD,
            |oid| oid == OLD,
            default_branch,
        )
    }

    #[test]
    fn lines_are_read_from_the_right_and_bad_ones_are_refused() {
        let spaced = format!("HEAD@{{1 day ago}} {HEAD} refs/heads/a {ZERO}\r\n");
        let lines = parse(&spaced).expect("lines");
        assert_eq!(lines[0].local_ref, "HEAD@{1 day ago}");
        assert_eq!(lines[0].remote_oid, ZERO);
        let long = "a".repeat(64);
        assert!(parse(&format!("refs/heads/a {long} refs/heads/a {long}\n")).is_ok());

        for bad in [
            String::new(),
            "\n".to_string(),
            "refs/heads/a".to_string(),
            format!("refs/heads/a {HEAD} refs/heads/a"),
            format!("refs/heads/a {HEAD} refs/heads/a nothex"),
            format!("refs/heads/a {HEAD} main {OLD}"),
            format!("refs/heads/a {HEAD} refs/heads/a {OLD}\ngarbage\n"),
        ] {
            assert!(parse(&bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn a_known_remote_commit_is_the_base_and_otherwise_the_default_branch() {
        let default = main_branch();
        let known = format!("refs/heads/a {HEAD} refs/heads/a {OLD}\n");
        assert_eq!(chosen(&known, Some(&default)).bases, [old()]);
        for remote_oid in [ZERO, OTHER] {
            let line = format!("refs/heads/a {HEAD} refs/heads/a {remote_oid}\n");
            let choice = chosen(&line, Some(&default));
            assert_eq!(choice.bases, std::slice::from_ref(&default));
            assert!(choice.notes.is_empty());

            let choice = chosen(&line, None);
            assert!(choice.bases.is_empty());
            assert!(
                choice.notes[0].contains("no default branch"),
                "{:?}",
                choice.notes
            );
        }
    }

    #[test]
    fn deletions_are_skipped_and_a_tag_and_another_commit_are_named() {
        let input = format!(
            "(delete) {ZERO} refs/heads/gone {OLD}\n\
             refs/tags/v1 {HEAD} refs/tags/v1 {ZERO}\n\
             refs/heads/other {OTHER} refs/heads/other {ZERO}\n"
        );
        let choice = chosen(&input, Some(&main_branch()));
        assert!(choice.bases.is_empty());
        assert_eq!(choice.notes.len(), 2, "{:?}", choice.notes);
        assert!(
            choice.notes[0].contains("refs/heads/other"),
            "{:?}",
            choice.notes
        );
        assert_eq!(choice.notes[1], "Not checked: refs/tags/v1 is a tag.");

        // Covered by a compared branch, whatever the order of the lines.
        let covered = format!(
            "refs/tags/v1 {HEAD} refs/tags/v1 {ZERO}\n\
             refs/heads/a {HEAD} refs/heads/a {OLD}\n"
        );
        assert!(chosen(&covered, None).notes.is_empty());
        let elsewhere = format!(
            "refs/heads/a {HEAD} refs/heads/a {OLD}\n\
             refs/tags/v2 {OTHER} refs/tags/v2 {ZERO}\n"
        );
        assert_eq!(
            chosen(&elsewhere, None).notes,
            ["Not checked: refs/tags/v2 is a tag."]
        );
    }

    #[test]
    fn several_lines_give_each_base_once() {
        let input = format!(
            "refs/heads/a {HEAD} refs/heads/a {OLD}\n\
             refs/heads/a {HEAD} refs/heads/b {ZERO}\n\
             refs/heads/a {HEAD} refs/heads/c {ZERO}\n"
        );
        let default = main_branch();
        assert_eq!(chosen(&input, Some(&default)).bases, [old(), default]);
    }

    #[test]
    fn pushed_work_is_unchecked_only_when_something_is_left_out() {
        let choice = |notes: &[&str]| {
            Ok(Choice {
                bases: vec![main_branch()],
                notes: notes.iter().map(|note| note.to_string()).collect(),
            })
        };
        assert_eq!(pushed_work(choice(&[])).last_line, None);
        // One branch compared and another not.
        let mixed = pushed_work(choice(&["Not checked: refs/heads/b"]));
        assert_eq!(mixed.last_line, Some(UNCHECKED_LINE));
        assert_eq!(mixed.bases, [main_branch()]);
        // Deletions only: no base and no note.
        assert_eq!(pushed_work(Ok(Choice::default())).last_line, None);
        let bad = pushed_work(Err("A ref line from Git could not be understood."));
        assert_eq!(bad.last_line, Some(UNCHECKED_LINE));
        let empty = pushed_work(parse("").map(|_| Choice::default()));
        assert_eq!(empty.last_line, Some(MAYBE_UNCHECKED_LINE));
    }
}
