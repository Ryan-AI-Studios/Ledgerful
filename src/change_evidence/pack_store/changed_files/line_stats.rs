//! Line counts and binary status for prepared change evidence.

use super::{PackResult, Work};
use gix::diff::blob::{Algorithm, Diff, InternedInput};

pub(super) const STATS_PAIR_BYTES: usize = 2 * 1024 * 1024;
const STATS_SIDE_LINES: u64 = 100_000;
pub(super) const STATS_TOTAL_BYTES: usize = 16 * 1024 * 1024;
pub(super) const BINARY_PROBE_BYTES: usize = 8000;
// An allowance for the interner, token and diff tables, not an allocator measurement.
const SCRATCH_BYTES_PER_LINE: u64 = 64;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct LineStats {
    additions: Option<u64>,
    deletions: Option<u64>,
    is_binary: Option<bool>,
}

impl LineStats {
    pub(super) const UNMEASURED: Self = Self {
        additions: None,
        deletions: None,
        is_binary: None,
    };

    pub(super) const fn binary() -> Self {
        Self {
            additions: None,
            deletions: None,
            is_binary: Some(true),
        }
    }

    pub(super) const fn text(additions: u64, deletions: u64) -> Self {
        Self {
            additions: Some(additions),
            deletions: Some(deletions),
            is_binary: Some(false),
        }
    }

    pub(super) const fn additions(self) -> Option<u64> {
        self.additions
    }

    pub(super) const fn deletions(self) -> Option<u64> {
        self.deletions
    }

    pub(super) const fn binary_flag(self) -> Option<bool> {
        self.is_binary
    }
}

pub(super) fn is_binary(blob: &[u8]) -> bool {
    blob.iter().take(BINARY_PROBE_BYTES).any(|byte| *byte == 0)
}

pub(super) fn count_lines(blob: &[u8]) -> u64 {
    let newlines = blob.iter().filter(|byte| **byte == b'\n').count();
    let trailing = usize::from(blob.last().is_some_and(|byte| *byte != b'\n'));
    // `usize` is at most 64 bits on every supported target.
    (newlines + trailing) as u64
}

pub(super) fn added(new: &[u8], binary: bool) -> LineStats {
    if binary {
        LineStats::binary()
    } else {
        LineStats::text(count_lines(new), 0)
    }
}

pub(super) fn deleted(old: &[u8], binary: bool) -> LineStats {
    if binary {
        LineStats::binary()
    } else {
        LineStats::text(0, count_lines(old))
    }
}

pub(super) fn identical(binary: bool) -> LineStats {
    if binary {
        LineStats::binary()
    } else {
        LineStats::text(0, 0)
    }
}

#[derive(Clone, Copy)]
pub(super) struct PairLines {
    old: u64,
    new: u64,
}

impl PairLines {
    pub(super) fn estimate(self) -> Option<usize> {
        usize::try_from(SCRATCH_BYTES_PER_LINE * (self.old + self.new)).ok()
    }
}

pub(super) fn pair_lines(old: &[u8], new: &[u8]) -> Option<PairLines> {
    if old.len().saturating_add(new.len()) > STATS_PAIR_BYTES {
        return None;
    }
    let old = count_lines(old);
    let new = count_lines(new);
    if old > STATS_SIDE_LINES || new > STATS_SIDE_LINES {
        return None;
    }
    Some(PairLines { old, new })
}

pub(super) fn modified(
    old: &[u8],
    new: &[u8],
    lines: PairLines,
    work: &mut Work<'_>,
) -> PackResult<LineStats> {
    let Some(estimate) = lines.estimate() else {
        return Ok(LineStats::UNMEASURED);
    };
    if work.read_limit(estimate, 0)? != estimate {
        return Ok(LineStats::UNMEASURED);
    }
    let Ok(_scratch) = work.memory_budget().reserve(estimate) else {
        return Ok(LineStats::UNMEASURED);
    };
    let input = InternedInput::new(old, new);
    let diff = Diff::compute(Algorithm::Myers, &input);
    // Callers collapse an error from this deadline check to unmeasured counts.
    work.charge(0)?;
    Ok(LineStats::text(
        u64::from(diff.count_additions()),
        u64::from(diff.count_removals()),
    ))
}

pub(super) struct StatsBudget {
    rows: usize,
    bytes: usize,
}

impl StatsBudget {
    pub(super) fn new(rows: usize) -> Self {
        Self {
            rows,
            bytes: STATS_TOTAL_BYTES,
        }
    }

    pub(super) fn has_row(&self) -> bool {
        self.rows > 0
    }

    pub(super) fn can_admit(&self, blob_bytes: usize) -> bool {
        self.bytes.checked_sub(blob_bytes).is_some()
    }

    pub(super) fn take_row(&mut self) -> bool {
        let Some(remaining) = self.rows.checked_sub(1) else {
            return false;
        };
        self.rows = remaining;
        true
    }

    pub(super) fn admit(&mut self, blob_bytes: usize) -> bool {
        let Some(remaining) = self.bytes.checked_sub(blob_bytes) else {
            return false;
        };
        self.bytes = remaining;
        true
    }

    pub(super) fn try_admit(&mut self, blob_bytes: usize) -> bool {
        if !self.has_row() || !self.can_admit(blob_bytes) {
            return false;
        }
        if !self.take_row() {
            return false;
        }
        self.admit(blob_bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::{
        LineStats, PairLines, STATS_TOTAL_BYTES, StatsBudget, added, count_lines, deleted,
        identical, is_binary, modified, pair_lines,
    };
    use crate::change_evidence::buffer::MemoryBudget;
    use crate::change_evidence::pack::Work;
    use gix::diff::blob::{Algorithm, Diff, InternedInput};
    use std::fmt::Write as _;
    use std::sync::atomic::AtomicBool;
    use std::time::{Duration, Instant};

    fn numbered_lines(count: usize, edits: &[usize]) -> Vec<u8> {
        let mut text = String::new();
        for index in 0..count {
            if edits.contains(&index) {
                text.push_str("edited\n");
            } else {
                writeln!(text, "{index}").unwrap();
            }
        }
        text.into_bytes()
    }

    #[test]
    fn gix_myers_counts_added_and_removed_lines_for_byte_slices() {
        let old: &[u8] = b"a\nb\nc\n";
        let new: &[u8] = b"a\nx\nc\nd\n";
        let input = InternedInput::new(old, new);
        let diff = Diff::compute(Algorithm::Myers, &input);
        assert_eq!(u64::from(diff.count_additions()), 2);
        assert_eq!(u64::from(diff.count_removals()), 1);
    }

    #[test]
    fn count_lines_matches_the_git_line_model() {
        assert_eq!(count_lines(b""), 0);
        assert_eq!(count_lines(b"a"), 1);
        assert_eq!(count_lines(b"a\n"), 1);
        assert_eq!(count_lines(b"a\nb"), 2);
        assert_eq!(count_lines(b"a\nb\n"), 2);
        assert_eq!(count_lines(b"a\r\nb\r\n"), 2);
    }

    #[test]
    fn is_binary_probes_only_the_first_8000_bytes() {
        let mut at_7999 = vec![b'a'; 7999];
        at_7999.push(0);
        assert!(is_binary(&at_7999));
        let mut at_8000 = vec![b'a'; 8000];
        at_8000.push(0);
        assert!(!is_binary(&at_8000));
        assert!(!is_binary(b""));
    }

    #[test]
    fn line_stats_constructors_cannot_mix_binary_and_counts() {
        let unmeasured = LineStats::UNMEASURED;
        assert_eq!(unmeasured.additions(), None);
        assert_eq!(unmeasured.deletions(), None);
        assert_eq!(unmeasured.binary_flag(), None);
        let binary = LineStats::binary();
        assert_eq!(binary.additions(), None);
        assert_eq!(binary.deletions(), None);
        assert_eq!(binary.binary_flag(), Some(true));
        let text = LineStats::text(3, 4);
        assert_eq!(text.additions(), Some(3));
        assert_eq!(text.deletions(), Some(4));
        assert_eq!(text.binary_flag(), Some(false));
    }

    #[test]
    fn added_deleted_and_identical_measure_without_diffing() {
        assert_eq!(added(b"x\ny\n", false), LineStats::text(2, 0));
        assert_eq!(deleted(b"x", false), LineStats::text(0, 1));
        assert_eq!(identical(false), LineStats::text(0, 0));
        assert_eq!(added(b"", false), LineStats::text(0, 0));
        assert_eq!(added(b"a\0b", is_binary(b"a\0b")), LineStats::binary());
        assert_eq!(identical(is_binary(b"\0")), LineStats::binary());
    }

    #[test]
    fn modified_counts_match_git_for_known_pairs() {
        let interrupted = AtomicBool::new(false);
        let memory = MemoryBudget::new(1024 * 1024);
        let mut work = Work::new(
            Instant::now() + Duration::from_secs(10),
            &interrupted,
            10_000_000,
            &memory,
        );
        assert_eq!(
            modified(
                b"a\nb\nc\n",
                b"a\nx\nc\n",
                pair_lines(b"a\nb\nc\n", b"a\nx\nc\n").unwrap(),
                &mut work,
            )
            .unwrap(),
            LineStats::text(1, 1)
        );
        assert_eq!(
            modified(
                b"a\r\nb\r\n",
                b"a\nb\n",
                pair_lines(b"a\r\nb\r\n", b"a\nb\n").unwrap(),
                &mut work,
            )
            .unwrap(),
            LineStats::text(2, 2)
        );
        assert_eq!(
            modified(
                b"a\nb",
                b"a\nb\n",
                pair_lines(b"a\nb", b"a\nb\n").unwrap(),
                &mut work,
            )
            .unwrap(),
            LineStats::text(1, 1)
        );
    }

    #[test]
    fn modified_over_the_pair_byte_cap_is_unmeasured() {
        let mut old = vec![b'a'; 1_100_000];
        old.push(b'c');
        let mut new = vec![b'b'; 1_100_000];
        new.push(b'd');
        assert!(pair_lines(&old, &new).is_none());
    }

    #[test]
    fn modified_over_the_line_cap_is_unmeasured_and_at_the_cap_is_measured() {
        let interrupted = AtomicBool::new(false);
        let memory = MemoryBudget::new(32 * 1024 * 1024);
        let mut work = Work::new(
            Instant::now() + Duration::from_secs(10),
            &interrupted,
            10_000_000,
            &memory,
        );
        let over_cap = numbered_lines(100_001, &[]);
        assert!(pair_lines(&over_cap, b"any\n").is_none());
        let old = numbered_lines(100_000, &[]);
        let new = numbered_lines(100_000, &[5_000]);
        let lines = pair_lines(&old, &new).unwrap();
        assert_eq!(
            modified(&old, &new, lines, &mut work).unwrap(),
            LineStats::text(1, 1)
        );
    }

    #[test]
    fn modified_with_too_little_memory_degrades_to_unmeasured() {
        let interrupted = AtomicBool::new(false);
        let memory = MemoryBudget::new(1024);
        let mut work = Work::new(
            Instant::now() + Duration::from_secs(10),
            &interrupted,
            10_000_000,
            &memory,
        );
        let old = numbered_lines(20, &[]);
        let new = numbered_lines(20, &[0]);
        let lines = pair_lines(&old, &new).unwrap();
        assert_eq!(
            modified(&old, &new, lines, &mut work).unwrap(),
            LineStats::UNMEASURED
        );
    }

    #[test]
    fn stats_budget_refuses_past_its_rows_and_bytes() {
        let mut budget = StatsBudget::new(2);
        assert!(budget.has_row());
        assert!(budget.can_admit(STATS_TOTAL_BYTES));
        assert!(!budget.can_admit(STATS_TOTAL_BYTES + 1));
        assert!(budget.take_row());
        assert!(budget.take_row());
        assert!(!budget.has_row());
        assert!(!budget.take_row());
        assert!(budget.admit(STATS_TOTAL_BYTES));
        assert!(!budget.admit(1));

        let mut budget = StatsBudget::new(2);
        assert!(budget.can_admit(STATS_TOTAL_BYTES - 1));
        assert!(budget.admit(STATS_TOTAL_BYTES - 1));
        assert!(!budget.admit(2));
        assert!(!budget.can_admit(2));
        assert!(budget.can_admit(1));
        assert!(budget.admit(1));
        assert!(!budget.admit(1));

        let mut budget = StatsBudget::new(1);
        assert!(budget.try_admit(4));
        assert!(!budget.try_admit(1));
        let mut budget = StatsBudget::new(2);
        assert!(!budget.try_admit(STATS_TOTAL_BYTES + 1));
        assert!(budget.try_admit(STATS_TOTAL_BYTES));
        assert!(!budget.try_admit(1));
    }

    #[test]
    fn diff_estimate_checks_bytes_and_lines_without_charging() {
        fn estimate(old: &[u8], new: &[u8]) -> Option<usize> {
            pair_lines(old, new).and_then(PairLines::estimate)
        }
        assert_eq!(estimate(b"a\n", b"b\n"), Some(128));
        let too_long = numbered_lines(100_001, &[]);
        assert_eq!(estimate(&too_long, b"b\n"), None);
        let over_bytes = vec![b'a'; 1_100_000];
        let other_bytes = vec![b'b'; 1_100_000];
        assert_eq!(estimate(&over_bytes, &other_bytes), None);
    }
}
