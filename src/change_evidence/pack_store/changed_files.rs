//! Exact path changes between two admitted immutable Git trees.
use super::super::contained::ReadBudget;
use super::super::git::{TreeDecodePolicy, read_loose};
use super::super::opaque::is_policy_config_path;
use super::super::tree_index::{
    OrderedEntry, TreeFile, TreeIndexWalk, TreePaths, copy_path, diff_path_cmp, is_evidence_path,
};
use super::{MAX_TRACKED_BLOB_BYTES, Observation, PackResult, Reservation, ReservedBytes, Work};
use gix::{ObjectId, objs::Kind};
use std::cmp::Ordering;
use std::sync::atomic::Ordering as AtomicOrdering;
use std::time::{Duration, Instant};

#[cfg(all(test, any(windows, target_os = "linux")))]
mod tests;

mod line_stats;

use line_stats::{BINARY_PROBE_BYTES, LineStats, STATS_PAIR_BYTES, STATS_TOTAL_BYTES, StatsBudget};

const MAX_ROWS: usize = 100;
const MAX_PATH_BYTES: usize = 256 * 1024;

/// Skip the optional count pass unless at least this much time remains before
/// the observation deadline. The production capture phase allows 30 s
/// (`capture_budget::CAPTURE_DURATION`) and the web request budget is 3.5 s;
/// 2 s is a small fraction of the capture phase and still leaves most of a
/// short request budget untouched.
const OPTIONAL_STATS_MARGIN: Duration = Duration::from_secs(2);
/// Once started, the optional count pass stops after this much time. It is an
/// eighth of the margin, so the pass leaves the remaining preparation well
/// inside the margin.
const OPTIONAL_STATS_SLICE: Duration = Duration::from_millis(250);
/// Work allowance for the detached local work counter used by the optional
/// pass. It is derived from the existing total stats byte cap so all reads and
/// diff preflights in one pass are bounded without touching `self.work`.
const OPTIONAL_STATS_WORK_UNITS: usize = 8 * STATS_TOTAL_BYTES;

#[derive(Clone, Copy)]
pub(crate) struct ChangedFileLimits {
    pub(crate) rows: usize,
    pub(crate) path_bytes: usize,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ChangedFileKind {
    Added,
    Deleted,
    Modified,
    Rewrite,
}

pub(crate) struct ChangedFile<'a> {
    pub(crate) kind: ChangedFileKind,
    path: ReservedBytes<'a>,
    old_path: Option<ReservedBytes<'a>>,
    pub(crate) additions: Option<u64>,
    pub(crate) deletions: Option<u64>,
    pub(crate) is_binary: Option<bool>,
}

impl ChangedFile<'_> {
    pub(crate) fn path(&self) -> &str {
        admitted_path(&self.path)
    }

    pub(crate) fn old_path(&self) -> Option<&str> {
        self.old_path.as_ref().map(admitted_path)
    }
}

fn admitted_path<'a>(path: &'a ReservedBytes<'_>) -> &'a str {
    std::str::from_utf8(path.as_ref()).expect("only admitted paths are projected")
}

fn projectable_path(path: &[u8]) -> bool {
    std::str::from_utf8(path).is_ok_and(is_evidence_path)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ChangedFileCompleteness {
    Complete,
    Partial {
        projection_limited: bool,
        paths_omitted: bool,
        entries_omitted: bool,
        rewrites_unresolved: bool,
    },
}

pub(crate) struct ChangedFiles<'a> {
    files: Vec<ChangedFile<'a>>,
    pub(crate) completeness: ChangedFileCompleteness,
    pub(crate) total: Option<usize>,
    pub(crate) omitted: Option<usize>,
    pub(super) head_has_unsupported_checkout_path: bool,
    pub(super) parent_has_special_entries: bool,
    pub(super) head_has_special_entries: bool,
    pub(super) has_ambiguous_special_entries: bool,
    pub(super) has_opaque_policy_input: bool,
    _table: Reservation<'a>,
}

#[derive(Clone, Copy)]
struct SpecialEntryFlags {
    parent: bool,
    head: bool,
    ambiguous: bool,
    policy_input: bool,
}

fn walk_has_opaque_policy_input(walk: &TreeIndexWalk<'_>) -> bool {
    walk.opaque_entries()
        .any(|(path, _, _)| is_policy_config_path(path))
        || walk.has_opaque_descendant(b".ledgerful")
}

impl<'a> ChangedFiles<'a> {
    pub(crate) fn files(&self) -> &[ChangedFile<'a>] {
        &self.files
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ChangedFileInput {
    Revision,
    ParentTree,
    HeadTree,
    ParentFile,
    HeadFile,
    PackInventory,
}

#[derive(Debug, Eq, PartialEq)]
pub(crate) enum ChangedFilesError {
    Budget(&'static str),
    Withheld(ChangedFileInput, &'static str),
}

type DiffResult<T> = Result<T, ChangedFilesError>;

#[derive(Clone, Copy)]
enum Change<'tree> {
    Added(TreeFile<'tree>),
    Deleted(TreeFile<'tree>),
    Modified(TreeFile<'tree>, TreeFile<'tree>),
    Rewrite(TreeFile<'tree>, TreeFile<'tree>),
}

impl<'a> Observation<'a> {
    pub(crate) fn observe_changed_files(
        &mut self,
        head: ObjectId,
        parent: ObjectId,
        limits: ChangedFileLimits,
    ) -> DiffResult<ChangedFiles<'a>> {
        self.observe_changed_files_with_measurement(head, parent, limits, true)
    }

    #[cfg(all(test, any(windows, target_os = "linux")))]
    fn observe_changed_files_unmeasured(
        &mut self,
        head: ObjectId,
        parent: ObjectId,
        limits: ChangedFileLimits,
    ) -> DiffResult<ChangedFiles<'a>> {
        self.observe_changed_files_with_measurement(head, parent, limits, false)
    }

    fn observe_changed_files_with_measurement(
        &mut self,
        head: ObjectId,
        parent: ObjectId,
        limits: ChangedFileLimits,
        measure_stats: bool,
    ) -> DiffResult<ChangedFiles<'a>> {
        let pair = checked(
            ChangedFileInput::Revision,
            self.observe_commit_pair(head, parent),
        )?;
        let old = checked(
            ChangedFileInput::ParentTree,
            self.walk_verified_tree(
                pair.parent_tree,
                TreePaths::ChangedFiles,
                TreeDecodePolicy::OrdinaryAndSpecial,
            ),
        )?;
        let new = checked(
            ChangedFileInput::HeadTree,
            self.walk_verified_tree(
                pair.head_tree,
                TreePaths::ChangedFiles,
                TreeDecodePolicy::OrdinaryAndSpecial,
            ),
        )?;
        let special_flags = SpecialEntryFlags {
            parent: old.has_opaque(),
            head: new.has_opaque(),
            ambiguous: old.has_ambiguous_special_entries() || new.has_ambiguous_special_entries(),
            policy_input: walk_has_opaque_policy_input(&old) || walk_has_opaque_policy_input(&new),
        };
        let capacity = work_result(old.files().checked_add(new.files()).ok_or("aggregate-cap"))?;
        let (mut changes, _table) = work_result(reserve_table(capacity, &mut self.work))?;
        let (skipped, rewrites_unresolved) =
            work_result(collect(&old, &new, &mut changes, &mut self.work))?;
        work_result(self.work.charge(changes.len()))?;
        let mut measurement = Measurement::new(measure_stats, limits.rows.min(MAX_ROWS));
        let mut gate = ProjectionGate::new(limits);
        for entry in &changes {
            let Some(change) = entry else { continue };
            let slot = if measurement.enabled && !gate.is_limited() {
                let (admitted, bytes) = change_projection(*change);
                if admitted { gate.admit(bytes) } else { None }
            } else {
                None
            };
            self.verify_changed_objects(*change, slot, &mut measurement)?;
        }
        checked(
            ChangedFileInput::PackInventory,
            self.confirm_pack_inventory(),
        )?;
        let mut files = work_result(project(
            &changes,
            rewrites_unresolved,
            skipped,
            new.has_unsupported_checkout_path(),
            special_flags,
            limits,
            &mut self.work,
        ))?;
        if measurement.enabled {
            self.measure_optional_pairs(
                &measurement.candidates,
                &mut measurement.rows,
                &mut measurement.budget,
            );
            for (file, measured) in files.files.iter_mut().zip(measurement.rows.iter()) {
                file.additions = measured.additions();
                file.deletions = measured.deletions();
                file.is_binary = measured.binary_flag();
            }
        }
        Ok(files)
    }

    fn verify_changed_objects(
        &mut self,
        change: Change<'_>,
        slot: Option<usize>,
        measurement: &mut Measurement,
    ) -> DiffResult<()> {
        let content_changed = matches!(change, Change::Modified(old, new) if old.id != new.id);
        let measure_slot = measurement.enabled && slot.is_some();
        let mut old_len = 0usize;
        let mut old_binary = false;
        if let Change::Deleted(old_file)
        | Change::Modified(old_file, _)
        | Change::Rewrite(old_file, _) = change
        {
            let old = checked(
                ChangedFileInput::ParentFile,
                self.object(old_file.id, Kind::Blob, MAX_TRACKED_BLOB_BYTES),
            )?;
            let bytes = old.as_ref();
            old_len = bytes.len();
            if measure_slot {
                old_binary = line_stats::is_binary(bytes);
            }
            match change {
                Change::Deleted(_) => {
                    let charge = if old_binary {
                        old_len.min(BINARY_PROBE_BYTES)
                    } else {
                        old_len
                    };
                    measurement.inline(slot, charge, || line_stats::deleted(bytes, old_binary));
                }
                Change::Rewrite(..) => {
                    let probe = old_len.min(BINARY_PROBE_BYTES);
                    measurement.inline(slot, probe, || line_stats::identical(old_binary));
                }
                Change::Modified(..) if !content_changed => {
                    let probe = old_len.min(BINARY_PROBE_BYTES);
                    measurement.inline(slot, probe, || line_stats::identical(old_binary));
                }
                _ => {}
            }
        }
        match change {
            Change::Added(file) => {
                let new = checked(
                    ChangedFileInput::HeadFile,
                    self.object(file.id, Kind::Blob, MAX_TRACKED_BLOB_BYTES),
                )?;
                let bytes = new.as_ref();
                let new_len = bytes.len();
                let new_binary = measure_slot && line_stats::is_binary(bytes);
                let charge = if new_binary {
                    new_len.min(BINARY_PROBE_BYTES)
                } else {
                    new_len
                };
                measurement.inline(slot, charge, || line_stats::added(bytes, new_binary));
            }
            Change::Modified(source, file) if content_changed => {
                let new = checked(
                    ChangedFileInput::HeadFile,
                    self.object(file.id, Kind::Blob, MAX_TRACKED_BLOB_BYTES),
                )?;
                let bytes = new.as_ref();
                let new_len = bytes.len();
                if measure_slot {
                    let new_binary = line_stats::is_binary(bytes);
                    if old_binary || new_binary {
                        let charge =
                            old_len.min(BINARY_PROBE_BYTES) + new_len.min(BINARY_PROBE_BYTES);
                        measurement.inline(slot, charge, LineStats::binary);
                    } else if old_len.saturating_add(new_len) <= STATS_PAIR_BYTES {
                        measurement.record_candidate(slot, source.id, file.id, old_len, new_len);
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn measure_optional_pairs(
        &self,
        candidates: &[Option<PairCandidate>; MAX_ROWS],
        stats: &mut [LineStats; MAX_ROWS],
        budget: &mut StatsBudget,
    ) {
        let _ = self.run_optional_stats_pass(candidates, stats, budget);
    }

    fn run_optional_stats_pass(
        &self,
        candidates: &[Option<PairCandidate>; MAX_ROWS],
        stats: &mut [LineStats; MAX_ROWS],
        budget: &mut StatsBudget,
    ) -> PackResult<()> {
        #[cfg(all(test, any(windows, target_os = "linux")))]
        {
            if optional_stats_test_hook::fail() {
                return Err("injected-optional-stats-failure");
            }
        }
        let now = optional_stats_now();
        let deadline = self.io.deadline();
        let Some(time_left) = deadline.checked_duration_since(now) else {
            return Ok(());
        };
        if time_left <= OPTIONAL_STATS_MARGIN {
            return Ok(());
        }
        let started = now;
        let slice = optional_stats_slice();
        let slice_deadline = started
            .checked_add(slice)
            .map_or(deadline, |limit| limit.min(deadline));
        let interrupted = self.work.interrupted();
        let memory = self.work.memory_budget();
        let mut work = Work::new(
            slice_deadline,
            interrupted,
            OPTIONAL_STATS_WORK_UNITS,
            memory,
        );
        let mut io = ReadBudget::new(STATS_TOTAL_BYTES, slice_deadline, interrupted);
        // The pass owns its local work and read budget; the stats budget is
        // shared with inline rows, and no observation counter is mutated.
        for candidate in candidates.iter().flatten() {
            let current = optional_stats_now();
            if interrupted.load(AtomicOrdering::Acquire)
                || work.is_exhausted()
                || current >= slice_deadline
            {
                break;
            }
            let total = candidate.old_len.saturating_add(candidate.new_len);
            if !budget.has_row() {
                break;
            }
            if total > STATS_PAIR_BYTES || !budget.can_admit(total) {
                continue;
            }
            if self.work.memory_remaining() < total {
                continue;
            }
            let Some(measured) =
                self.measure_optional_pair(candidate, &mut work, &mut io, slice_deadline)
            else {
                continue;
            };
            if !budget.try_admit(total) {
                continue;
            }
            if let Some(slot) = stats.get_mut(candidate.row) {
                *slot = measured;
            }
        }
        Ok(())
    }

    fn measure_optional_pair(
        &self,
        candidate: &PairCandidate,
        work: &mut Work<'a>,
        io: &mut ReadBudget<'_>,
        slice_deadline: Instant,
    ) -> Option<LineStats> {
        let old = self.optional_object(candidate.old, work, io).ok()?;
        if optional_stats_now() >= slice_deadline {
            return None;
        }
        let new = self.optional_object(candidate.new, work, io).ok()?;
        if optional_stats_now() >= slice_deadline {
            return None;
        }
        let old_bytes = old.as_ref();
        let new_bytes = new.as_ref();
        if old_bytes.len() != candidate.old_len || new_bytes.len() != candidate.new_len {
            return None;
        }
        if line_stats::is_binary(old_bytes) || line_stats::is_binary(new_bytes) {
            return None;
        }
        let lines = line_stats::pair_lines(old_bytes, new_bytes)?;
        match line_stats::modified(old_bytes, new_bytes, lines, work) {
            Ok(measured) if measured != LineStats::UNMEASURED => Some(measured),
            _ => None,
        }
    }

    fn optional_object(
        &self,
        id: ObjectId,
        work: &mut Work<'a>,
        io: &mut ReadBudget<'_>,
    ) -> PackResult<ReservedBytes<'a>> {
        match read_loose(&self.root, id, Kind::Blob, MAX_TRACKED_BLOB_BYTES, work, io) {
            Err("missing-loose-object") => {}
            result => return result,
        }
        match &self.packs {
            Some(Ok(packs)) => packs.object(id, Kind::Blob, Some(MAX_TRACKED_BLOB_BYTES), work),
            Some(Err(error)) => Err(*error),
            None => Err("missing-loose-object"),
        }
    }
}

#[derive(Clone, Copy)]
struct PairCandidate {
    row: usize,
    old: ObjectId,
    new: ObjectId,
    old_len: usize,
    new_len: usize,
}

struct Measurement {
    enabled: bool,
    budget: StatsBudget,
    rows: [LineStats; MAX_ROWS],
    candidates: [Option<PairCandidate>; MAX_ROWS],
}

impl Measurement {
    fn new(enabled: bool, rows: usize) -> Self {
        Self {
            enabled,
            budget: StatsBudget::new(if enabled { rows } else { 0 }),
            rows: [LineStats::UNMEASURED; MAX_ROWS],
            candidates: [None; MAX_ROWS],
        }
    }

    fn inline(&mut self, slot: Option<usize>, bytes: usize, stats: impl FnOnce() -> LineStats) {
        if !self.enabled {
            return;
        }
        let Some(slot) = slot else { return };
        if slot >= MAX_ROWS || !self.budget.try_admit(bytes) {
            return;
        }
        let measured = stats();
        if let Some(row) = self.rows.get_mut(slot) {
            *row = measured;
            #[cfg(all(test, any(windows, target_os = "linux")))]
            optional_stats_test_hook::record_inline_measured();
        }
    }

    fn record_candidate(
        &mut self,
        slot: Option<usize>,
        old: ObjectId,
        new: ObjectId,
        old_len: usize,
        new_len: usize,
    ) {
        if !self.enabled {
            return;
        }
        let Some(row) = slot else { return };
        if row >= MAX_ROWS {
            return;
        }
        if let Some(entry) = self.candidates.get_mut(row) {
            *entry = Some(PairCandidate {
                row,
                old,
                new,
                old_len,
                new_len,
            });
            #[cfg(all(test, any(windows, target_os = "linux")))]
            optional_stats_test_hook::record_queued_candidate();
        }
    }
}

fn checked<T>(input: ChangedFileInput, result: PackResult<T>) -> DiffResult<T> {
    result.map_err(|reason| match reason {
        "deadline"
        | "work-cap"
        | "memory-cap"
        | "aggregate-cap"
        | "pack-read-cap"
        | "allocation"
        | "allocation-cap"
        | "tree-walk-entry-cap"
        | "tree-depth-cap"
        | "tree-path-cap"
        | "tree-byte-cap"
        | "tree-entry-cap"
        | "declared-size-cap"
        | "stored-bytes-cap"
        | "pack-cap"
        | "index-entry-cap" => ChangedFilesError::Budget(reason),
        _ => ChangedFilesError::Withheld(input, reason),
    })
}

fn work_result<T>(result: PackResult<T>) -> DiffResult<T> {
    result.map_err(ChangedFilesError::Budget)
}

fn reserve_table<'a, T>(
    count: usize,
    work: &mut Work<'a>,
) -> PackResult<(Vec<T>, Reservation<'a>)> {
    let size = count * size_of::<T>();
    work.charge(size)?;
    if work.read_limit(size, 0)? != size {
        return Err("memory-cap");
    }
    let held = work
        .memory_budget()
        .reserve(size)
        .map_err(|_| "memory-cap")?;
    let mut rows = Vec::new();
    rows.try_reserve_exact(count).map_err(|_| "allocation")?;
    if rows.capacity() != count {
        return Err("memory-cap");
    }
    Ok((rows, held))
}

fn add_skipped(skipped: &mut usize) -> PackResult<()> {
    *skipped = skipped.checked_add(1).ok_or("aggregate-cap")?;
    Ok(())
}

fn collect<'a, 'tree>(
    old: &'tree TreeIndexWalk<'a>,
    new: &'tree TreeIndexWalk<'a>,
    changes: &mut Vec<Option<Change<'tree>>>,
    work: &mut Work<'a>,
) -> PackResult<(usize, bool)> {
    let mut left = old.diff_entries_in_path_order(work)?.peekable();
    let mut right = new.diff_entries_in_path_order(work)?.peekable();
    let mut skipped = 0usize;
    loop {
        work.charge(1)?;
        let order = match (left.peek(), right.peek()) {
            (Some(a), Some(b)) => {
                let a_path: &[u8] = match a {
                    OrderedEntry::File(file) => file.path,
                    OrderedEntry::Opaque { path, .. } => path,
                };
                let b_path: &[u8] = match b {
                    OrderedEntry::File(file) => file.path,
                    OrderedEntry::Opaque { path, .. } => path,
                };
                work.charge(2 * (a_path.len().min(b_path.len()) + 1))?;
                diff_path_cmp(a_path, b_path)
            }
            (Some(_), None) => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            (None, None) => break,
        };
        match order {
            Ordering::Less => match left.next() {
                Some(OrderedEntry::File(file)) => changes.push(Some(Change::Deleted(file))),
                Some(OrderedEntry::Opaque { .. }) => add_skipped(&mut skipped)?,
                None => {}
            },
            Ordering::Greater => match right.next() {
                Some(OrderedEntry::File(file)) => changes.push(Some(Change::Added(file))),
                Some(OrderedEntry::Opaque { .. }) => add_skipped(&mut skipped)?,
                None => {}
            },
            Ordering::Equal => {
                if let Some((left_entry, right_entry)) = left.next().zip(right.next()) {
                    match (left_entry, right_entry) {
                        (OrderedEntry::File(a), OrderedEntry::File(b)) => {
                            if a.id != b.id || a.executable != b.executable {
                                changes.push(Some(Change::Modified(a, b)));
                            }
                        }
                        (
                            OrderedEntry::Opaque {
                                kind: left_kind,
                                id: left_id,
                                ..
                            },
                            OrderedEntry::Opaque {
                                kind: right_kind,
                                id: right_id,
                                ..
                            },
                        ) if left_kind == right_kind && left_id == right_id => {}
                        _ => add_skipped(&mut skipped)?,
                    }
                }
            }
        }
    }
    match_exact_rewrites(old, new, changes, work)?;
    work.charge(2 * changes.len())?;
    let rewrites_unresolved = changes
        .iter()
        .any(|change| matches!(change, Some(Change::Added(_))))
        && changes
            .iter()
            .any(|change| matches!(change, Some(Change::Deleted(_))));
    Ok((skipped, rewrites_unresolved))
}

fn match_exact_rewrites<'a, 'tree>(
    old: &TreeIndexWalk<'a>,
    new: &TreeIndexWalk<'a>,
    changes: &mut [Option<Change<'tree>>],
    work: &mut Work<'a>,
) -> PackResult<()> {
    work.charge(changes.len())?;
    if !changes
        .iter()
        .any(|change| matches!(change, Some(Change::Deleted(_))))
    {
        return Ok(());
    }
    for index in 0..changes.len() {
        work.charge(1)?;
        let Some(Change::Added(destination)) = changes[index] else {
            continue;
        };
        if destination.id == ObjectId::empty_blob(destination.id.kind()) {
            continue;
        }
        work.charge(changes.len() * (size_of::<ObjectId>() + 1))?;
        let Some(source_index) = changes.iter().position(|change| {
            matches!(change, Some(Change::Deleted(source)) if source.id == destination.id && source.executable == destination.executable)
        }) else {
            continue;
        };
        if !unique_id(old, destination.id, work)? || !unique_id(new, destination.id, work)? {
            continue;
        }
        if let Some(Change::Deleted(source)) = changes[source_index].take() {
            changes[index] = Some(Change::Rewrite(source, destination));
        }
    }
    Ok(())
}

fn unique_id(walk: &TreeIndexWalk<'_>, id: ObjectId, work: &mut Work<'_>) -> PackResult<bool> {
    work.charge(walk.directory_count() + walk.files() * (size_of::<ObjectId>() + 1))?;
    let count = walk
        .tracked_files()
        .filter(|(_, candidate, _)| *candidate == id)
        .take(2)
        .count();
    Ok(count == 1)
}

fn parts(change: Change<'_>) -> (ChangedFileKind, TreeFile<'_>, Option<TreeFile<'_>>) {
    match change {
        Change::Added(file) => (ChangedFileKind::Added, file, None),
        Change::Deleted(file) => (ChangedFileKind::Deleted, file, None),
        Change::Modified(source, file) => (ChangedFileKind::Modified, file, Some(source)),
        Change::Rewrite(source, file) => (ChangedFileKind::Rewrite, file, Some(source)),
    }
}

fn rewrite_source<'tree>(
    kind: ChangedFileKind,
    prior: Option<TreeFile<'tree>>,
) -> Option<&'tree [u8]> {
    prior
        .filter(|_| kind == ChangedFileKind::Rewrite)
        .map(|file| file.path)
}

fn paths_admitted(file: TreeFile<'_>, prior: Option<TreeFile<'_>>, old: Option<&[u8]>) -> bool {
    !(file.checkout_ambiguous
        || prior.is_some_and(|source| source.checkout_ambiguous)
        || !projectable_path(file.path)
        || old.is_some_and(|path| !projectable_path(path)))
}

fn change_projection(change: Change<'_>) -> (bool, usize) {
    let (kind, file, prior) = parts(change);
    let old = rewrite_source(kind, prior);
    let bytes = file.path.len() + old.map_or(0, <[u8]>::len);
    (paths_admitted(file, prior, old), bytes)
}

struct ProjectionGate {
    row_limit: usize,
    rows: usize,
    path_bytes: usize,
    limited: bool,
}

impl ProjectionGate {
    fn new(limits: ChangedFileLimits) -> Self {
        Self {
            row_limit: limits.rows.min(MAX_ROWS),
            rows: 0,
            path_bytes: limits.path_bytes.min(MAX_PATH_BYTES),
            limited: false,
        }
    }

    fn admit(&mut self, bytes: usize) -> Option<usize> {
        if self.limited || self.rows >= self.row_limit {
            self.limited = true;
            return None;
        }
        let Some(remaining) = self.path_bytes.checked_sub(bytes) else {
            self.limited = true;
            return None;
        };
        self.path_bytes = remaining;
        let slot = self.rows;
        self.rows += 1;
        Some(slot)
    }

    fn is_limited(&self) -> bool {
        self.limited
    }
}

fn project<'a>(
    changes: &[Option<Change<'_>>],
    rewrites_unresolved: bool,
    skipped: usize,
    head_has_unsupported_checkout_path: bool,
    special_flags: SpecialEntryFlags,
    limits: ChangedFileLimits,
    work: &mut Work<'a>,
) -> PackResult<ChangedFiles<'a>> {
    work.charge(2 * changes.len())?;
    let count = changes.iter().flatten().count();
    let total_count = count.checked_add(skipped).ok_or("aggregate-cap")?;
    let row_limit = limits.rows.min(MAX_ROWS).min(count);
    let mut gate = ProjectionGate::new(limits);
    let (mut files, table) = reserve_table(row_limit, work)?;
    let mut paths_omitted = false;
    for entry in changes {
        let Some(change) = entry else { continue };
        work.charge(1)?;
        let (kind, file, prior) = parts(*change);
        let path = file.path;
        let old = rewrite_source(kind, prior);
        let bytes = path.len() + old.map_or(0, <[u8]>::len);
        work.charge(bytes)?;
        if !paths_admitted(file, prior, old) {
            paths_omitted = true;
            continue;
        }
        if gate.admit(bytes).is_none() {
            continue;
        }
        files.push(ChangedFile {
            kind,
            path: copy_path(&[], path, work)?,
            old_path: old.map(|path| copy_path(&[], path, work)).transpose()?,
            additions: None,
            deletions: None,
            is_binary: None,
        });
    }
    let projection_limited = gate.is_limited();
    let entries_omitted = skipped > 0;
    let completeness =
        if projection_limited || paths_omitted || entries_omitted || rewrites_unresolved {
            ChangedFileCompleteness::Partial {
                projection_limited,
                paths_omitted,
                entries_omitted,
                rewrites_unresolved,
            }
        } else {
            ChangedFileCompleteness::Complete
        };
    let (total, omitted) = if rewrites_unresolved {
        (None, None)
    } else {
        let omitted = total_count
            .checked_sub(files.len())
            .ok_or("aggregate-cap")?;
        if files.len().checked_add(omitted) != Some(total_count) {
            return Err("aggregate-cap");
        }
        (Some(total_count), Some(omitted))
    };
    work.charge(0)?;
    Ok(ChangedFiles {
        files,
        completeness,
        total,
        omitted,
        head_has_unsupported_checkout_path,
        parent_has_special_entries: special_flags.parent,
        head_has_special_entries: special_flags.head,
        has_ambiguous_special_entries: special_flags.ambiguous,
        has_opaque_policy_input: special_flags.policy_input,
        _table: table,
    })
}

#[cfg(all(test, any(windows, target_os = "linux")))]
mod optional_stats_test_hook {
    use std::cell::Cell;
    use std::time::{Duration, Instant};

    thread_local! {
        static NOW: Cell<Option<Instant>> = const { Cell::new(None) };
        static CLOCK_STEP: Cell<Duration> = const { Cell::new(Duration::ZERO) };
        static FAIL: Cell<bool> = const { Cell::new(false) };
        static SLICE: Cell<Option<Duration>> = const { Cell::new(None) };
        static QUEUED_CANDIDATES: Cell<usize> = const { Cell::new(0) };
        static INLINE_MEASURED: Cell<usize> = const { Cell::new(0) };
    }

    pub(super) fn reset() {
        NOW.with(|slot| slot.set(None));
        CLOCK_STEP.with(|slot| slot.set(Duration::ZERO));
        FAIL.with(|slot| slot.set(false));
        SLICE.with(|slot| slot.set(None));
        QUEUED_CANDIDATES.with(|slot| slot.set(0));
        INLINE_MEASURED.with(|slot| slot.set(0));
    }

    pub(super) fn set_clock(now: Option<Instant>, step: Duration) {
        NOW.with(|slot| slot.set(now));
        CLOCK_STEP.with(|slot| slot.set(step));
    }

    pub(super) fn now() -> Instant {
        NOW.with(|slot| match slot.get() {
            Some(now) => {
                let step = CLOCK_STEP.with(|step| step.get());
                if !step.is_zero()
                    && let Some(next) = now.checked_add(step)
                {
                    slot.set(Some(next));
                }
                now
            }
            None => Instant::now(),
        })
    }

    pub(super) fn set_fail(fail: bool) {
        FAIL.with(|slot| slot.set(fail));
    }

    pub(super) fn fail() -> bool {
        FAIL.with(|slot| slot.get())
    }

    pub(super) fn set_slice(slice: Option<Duration>) {
        SLICE.with(|slot| slot.set(slice));
    }

    pub(super) fn slice() -> Option<Duration> {
        SLICE.with(|slot| slot.get())
    }

    pub(super) fn record_queued_candidate() {
        QUEUED_CANDIDATES.with(|slot| slot.set(slot.get().saturating_add(1)));
    }

    pub(super) fn queued_candidates() -> usize {
        QUEUED_CANDIDATES.with(|slot| slot.get())
    }

    pub(super) fn record_inline_measured() {
        INLINE_MEASURED.with(|slot| slot.set(slot.get().saturating_add(1)));
    }

    pub(super) fn inline_measured() -> usize {
        INLINE_MEASURED.with(|slot| slot.get())
    }
}

#[cfg(all(test, any(windows, target_os = "linux")))]
fn optional_stats_now() -> Instant {
    optional_stats_test_hook::now()
}

#[cfg(not(all(test, any(windows, target_os = "linux"))))]
fn optional_stats_now() -> Instant {
    Instant::now()
}

#[cfg(all(test, any(windows, target_os = "linux")))]
fn optional_stats_slice() -> Duration {
    optional_stats_test_hook::slice().unwrap_or(OPTIONAL_STATS_SLICE)
}

#[cfg(not(all(test, any(windows, target_os = "linux"))))]
fn optional_stats_slice() -> Duration {
    OPTIONAL_STATS_SLICE
}
