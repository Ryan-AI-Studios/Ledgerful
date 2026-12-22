//! Bounded worklist and path lookup for one tree-to-staged comparison.
use super::buffer::{Reservation, ReservedBytes};
use super::git::TreeDecodePolicy;
use super::opaque::{
    OpaqueKind, TreeEntryClass, classify_mode, safe_opaque_component, validate_opaque_path,
};
use super::pack::Work;
use gix::ObjectId;
use gix::index::entry::Mode;
use gix::objs::tree::EntryRef;
use gix::validate::path::{component, component::Options};
use std::cmp::Ordering;
use std::mem::size_of;

pub(super) type TreeIndexResult<T> = Result<T, &'static str>;
const MAX_NODES: usize = 4_096;
const MAX_DEPTH: usize = 32;
pub(super) const MAX_PATH_BYTES: usize = 4_094;
pub(super) const MAX_COMPONENT_BYTES: usize = 255;

pub(crate) fn is_evidence_path(path: &str) -> bool {
    !path.is_empty()
        && path.len() <= MAX_PATH_BYTES
        && path
            .split('/')
            .all(|entry| is_evidence_component(entry.as_bytes()))
}

fn is_evidence_component(name: &[u8]) -> bool {
    !name.is_empty()
        && name.len() <= MAX_COMPONENT_BYTES
        && !name.eq_ignore_ascii_case(b".ledgerful")
        && name
            .iter()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(byte))
        && component(name.into(), None, Options::default()).is_ok()
}

struct WalkEntry<'a> {
    path: ReservedBytes<'a>,
    depth: usize,
    class: TreeEntryClass,
    id: ObjectId,
    checkout_ambiguous: bool,
}

pub(super) struct PendingTree<'a> {
    path: ReservedBytes<'a>,
    depth: usize,
    pub(super) id: ObjectId,
    checkout_ambiguous: bool,
}

#[derive(Clone, Copy)]
pub(super) struct TreeFile<'a> {
    pub(super) path: &'a [u8],
    pub(super) id: ObjectId,
    pub(super) executable: bool,
    pub(super) checkout_ambiguous: bool,
}

pub(super) struct TreeIndexWalk<'a> {
    entries: Vec<WalkEntry<'a>>,
    by_path: Vec<usize>,
    files: usize,
    opaque: usize,
    limit: usize,
    paths: TreePaths,
    decode: TreeDecodePolicy,
    unsupported_checkout_path: bool,
    _tables: Reservation<'a>,
}

pub(super) enum TreePaths {
    Strict,
    ChangedFiles,
}

#[derive(Clone, Copy, Eq, PartialEq)]
pub(super) enum ExpectedEntry {
    Directory,
    File,
    Link,
    Gitlink,
}

pub(super) enum OrderedEntry<'tree> {
    File(TreeFile<'tree>),
    Opaque {
        path: &'tree [u8],
        kind: OpaqueKind,
        id: ObjectId,
    },
}

impl<'a> TreeIndexWalk<'a> {
    pub(super) fn new(
        paths: TreePaths,
        decode: TreeDecodePolicy,
        work: &mut Work<'a>,
    ) -> TreeIndexResult<Self> {
        Self::with_limit(paths, decode, MAX_NODES, work)
    }

    pub(super) fn with_limit(
        paths: TreePaths,
        decode: TreeDecodePolicy,
        limit: usize,
        work: &mut Work<'a>,
    ) -> TreeIndexResult<Self> {
        let bytes = limit * (size_of::<WalkEntry<'a>>() + size_of::<usize>());
        let tables = reserve(work, bytes)?;
        let mut entries = Vec::new();
        let mut by_path = Vec::new();
        entries.try_reserve_exact(limit).map_err(|_| "allocation")?;
        by_path.try_reserve_exact(limit).map_err(|_| "allocation")?;
        if entries.capacity() != limit || by_path.capacity() != limit {
            return Err("memory-cap");
        }
        Ok(Self {
            entries,
            by_path,
            files: 0,
            opaque: 0,
            limit,
            paths,
            decode,
            unsupported_checkout_path: false,
            _tables: tables,
        })
    }

    pub(super) fn files(&self) -> usize {
        self.files
    }

    pub(super) fn opaque_count(&self) -> usize {
        self.opaque
    }

    pub(super) fn has_opaque(&self) -> bool {
        self.opaque != 0
    }

    pub(super) fn has_unsupported_checkout_path(&self) -> bool {
        self.unsupported_checkout_path
    }

    pub(super) fn has_ambiguous_special_entries(&self) -> bool {
        self.entries
            .iter()
            .any(|entry| entry.class.is_opaque() && entry.checkout_ambiguous)
    }

    pub(super) fn opaque_entries(
        &self,
    ) -> impl Iterator<Item = (&[u8], OpaqueKind, ObjectId)> + '_ {
        self.entries.iter().filter_map(|entry| {
            entry
                .class
                .opaque_kind()
                .map(|kind| (entry.path.as_ref(), kind, entry.id))
        })
    }

    /// A tree without opaque entries answers at once and charges nothing.
    pub(super) fn opaque_kind(
        &self,
        path: &[u8],
        work: &mut Work<'a>,
    ) -> TreeIndexResult<Option<OpaqueKind>> {
        if !self.has_opaque() {
            return Ok(None);
        }
        let Ok(index) = self.find_path(path, work)? else {
            return Ok(None);
        };
        let entry = &self.entries[self.by_path[index]];
        work.charge(path.len())?;
        Ok(if entry.path.as_ref() == path {
            entry.class.opaque_kind()
        } else {
            None
        })
    }

    pub(super) fn has_opaque_descendant(&self, directory: &[u8]) -> bool {
        self.has_opaque()
            && self.entries.iter().any(|entry| {
                let path: &[u8] = entry.path.as_ref();
                entry.class.is_opaque()
                    && (directory.is_empty()
                        || (path.starts_with(directory)
                            && path.get(directory.len()) == Some(&b'/')))
            })
    }

    pub(super) fn directory_count(&self) -> usize {
        self.entries.len() - self.files - self.opaque
    }

    pub(super) fn expected_entry(
        &self,
        path: &[u8],
        work: &mut Work<'a>,
    ) -> TreeIndexResult<Option<ExpectedEntry>> {
        let Ok(index) = self.find_path(path, work)? else {
            return Ok(None);
        };
        let entry = &self.entries[self.by_path[index]];
        work.charge(path.len())?;
        if entry.path.as_ref() != path {
            return Err("inventory-tracked-alias");
        }
        Ok(Some(match entry.class {
            TreeEntryClass::Directory => ExpectedEntry::Directory,
            TreeEntryClass::File | TreeEntryClass::Executable => ExpectedEntry::File,
            TreeEntryClass::Link => ExpectedEntry::Link,
            TreeEntryClass::Gitlink => ExpectedEntry::Gitlink,
        }))
    }

    pub(super) fn direct_child_count(
        &self,
        parent: &[u8],
        work: &mut Work<'a>,
    ) -> TreeIndexResult<usize> {
        let prefix = parent
            .iter()
            .copied()
            .chain((!parent.is_empty()).then_some(b'/'));
        let prefix_len = parent.len() + usize::from(!parent.is_empty());
        let comparisons = (usize::BITS - self.by_path.len().leading_zeros()) as usize + 1;
        work.charge(comparisons * (prefix_len + 1))?;
        let start = self.by_path.partition_point(|&index| {
            self.entries[index]
                .path
                .as_ref()
                .iter()
                .map(u8::to_ascii_lowercase)
                .cmp(prefix.clone().map(|byte| byte.to_ascii_lowercase()))
                .is_lt()
        });
        let mut count = 0;
        for index in &self.by_path[start..] {
            let path = self.entries[*index].path.as_ref();
            work.charge(prefix_len + 1)?;
            if !path.iter().copied().take(prefix_len).eq(prefix.clone()) {
                break;
            }
            let tail = &path[prefix_len..];
            work.charge(tail.len())?;
            count += usize::from(!tail.contains(&b'/'));
        }
        Ok(count)
    }

    pub(super) fn tracked_directories<'tree>(
        &'tree self,
        work: &mut Work<'a>,
    ) -> TreeIndexResult<impl Iterator<Item = &'tree [u8]> + use<'a, 'tree>> {
        work.charge(self.entries.len())?;
        Ok(self.by_path.iter().filter_map(|&index| {
            let entry = &self.entries[index];
            entry.class.is_directory().then_some(entry.path.as_ref())
        }))
    }

    pub(super) fn tracked_files(&self) -> impl Iterator<Item = (&[u8], ObjectId, bool)> {
        self.entries
            .iter()
            .filter(|entry| entry.class.is_file())
            .map(|entry| {
                (
                    entry.path.as_ref(),
                    entry.id,
                    entry.class == TreeEntryClass::Executable,
                )
            })
    }

    pub(super) fn files_in_path_order<'tree>(
        &'tree self,
        work: &mut Work<'a>,
    ) -> TreeIndexResult<impl Iterator<Item = TreeFile<'tree>> + use<'a, 'tree>> {
        work.charge(self.by_path.len())?;
        Ok(self.by_path.iter().filter_map(|&index| {
            let entry = &self.entries[index];
            entry.class.is_file().then_some(TreeFile {
                path: entry.path.as_ref(),
                id: entry.id,
                executable: entry.class == TreeEntryClass::Executable,
                checkout_ambiguous: entry.checkout_ambiguous,
            })
        }))
    }

    pub(super) fn diff_entries_in_path_order<'tree>(
        &'tree self,
        work: &mut Work<'a>,
    ) -> TreeIndexResult<impl Iterator<Item = OrderedEntry<'tree>> + use<'a, 'tree>> {
        work.charge(self.by_path.len())?;
        Ok(self.by_path.iter().filter_map(|&index| {
            let entry = &self.entries[index];
            if entry.class.is_file() {
                Some(OrderedEntry::File(TreeFile {
                    path: entry.path.as_ref(),
                    id: entry.id,
                    executable: entry.class == TreeEntryClass::Executable,
                    checkout_ambiguous: entry.checkout_ambiguous,
                }))
            } else {
                entry.class.opaque_kind().map(|kind| OrderedEntry::Opaque {
                    path: entry.path.as_ref(),
                    kind,
                    id: entry.id,
                })
            }
        }))
    }

    pub(super) fn push(
        &mut self,
        parent: Option<&PendingTree<'_>>,
        entry: EntryRef<'_>,
        work: &mut Work<'a>,
    ) -> TreeIndexResult<()> {
        let class = classify_mode(entry.mode)?;
        let prefix = parent.map_or(&[][..], |tree| tree.path.as_ref());
        let depth = parent.map_or(1, |tree| tree.depth + 1);
        if self.entries.len() == self.limit {
            return Err("tree-walk-entry-cap");
        }
        if depth > MAX_DEPTH {
            return Err("tree-depth-cap");
        }
        let name: &[u8] = entry.filename.as_ref();
        if class.is_opaque() {
            if self.decode == TreeDecodePolicy::OrdinaryOnly {
                return Err("unsupported-tree-mode");
            }
            if !safe_opaque_component(name) {
                return Err("unsupported-tree-path");
            }
            let total = path_len(prefix, name);
            if total > MAX_PATH_BYTES {
                return Err("tree-path-cap");
            }
            let mut joined = [0u8; MAX_PATH_BYTES];
            joined[..prefix.len()].copy_from_slice(prefix);
            let mut at = prefix.len();
            if !prefix.is_empty() {
                joined[at] = b'/';
                at += 1;
            }
            joined[at..total].copy_from_slice(name);
            validate_opaque_path(&joined[..total])?;
        } else {
            match self.paths {
                TreePaths::Strict => {
                    if !is_evidence_component(name) {
                        return Err("unsupported-tree-path");
                    }
                    if path_len(prefix, name) > MAX_PATH_BYTES {
                        return Err("tree-path-cap");
                    }
                }
                // Raw components never reach a filesystem lookup in the diff. Keep the
                // hierarchy unambiguous while retaining names that cannot be projected.
                TreePaths::ChangedFiles if name.contains(&b'/') => {
                    return Err("invalid-tree-entry");
                }
                TreePaths::ChangedFiles => {
                    work.charge(name.len())?;
                    self.unsupported_checkout_path |=
                        !is_evidence_component(name) || path_len(prefix, name) > MAX_PATH_BYTES;
                }
            }
        }
        let path = copy_path(prefix, name, work)?;
        let mut checkout_ambiguous = parent.is_some_and(|tree| tree.checkout_ambiguous);
        let slot = match self.paths {
            TreePaths::Strict => self.find_path(path.as_ref(), work)?,
            TreePaths::ChangedFiles => self.search_path(path.as_ref(), diff_path_cmp, 2, work)?,
        }
        .err()
        .ok_or("tree-path-alias")?;
        if matches!(self.paths, TreePaths::ChangedFiles) {
            let mut ordinary_ambiguous = !class.is_opaque() && checkout_ambiguous;
            // A directory's siblings are all discovered before its children, so
            // descendants inherit any ambiguity already found for their parent.
            for neighbor in [slot.checked_sub(1), Some(slot)].into_iter().flatten() {
                if let Some(&index) = self.by_path.get(neighbor) {
                    work.charge(path.as_ref().len() + 1)?;
                    let other = &mut self.entries[index];
                    if folded_cmp(other.path.as_ref(), path.as_ref()).is_eq() {
                        other.checkout_ambiguous = true;
                        checkout_ambiguous = true;
                        if !class.is_opaque() || !other.class.is_opaque() {
                            ordinary_ambiguous = true;
                        }
                    }
                }
            }
            self.unsupported_checkout_path |= ordinary_ambiguous;
        }
        work.charge((self.by_path.len() - slot) * size_of::<usize>())?;
        self.files += usize::from(class.is_file());
        self.opaque += usize::from(class.is_opaque());
        self.by_path.insert(slot, self.entries.len());
        self.entries.push(WalkEntry {
            path,
            depth,
            class,
            id: entry.oid.to_owned(),
            checkout_ambiguous,
        });
        Ok(())
    }

    pub(super) fn next_tree(
        &self,
        cursor: &mut usize,
        work: &mut Work<'a>,
    ) -> TreeIndexResult<Option<PendingTree<'a>>> {
        while let Some(entry) = self.entries.get(*cursor) {
            *cursor += 1;
            work.charge(1)?;
            if entry.class.is_directory() {
                let path = copy_path(&[], entry.path.as_ref(), work)?;
                return Ok(Some(PendingTree {
                    path,
                    depth: entry.depth,
                    id: entry.id,
                    checkout_ambiguous: entry.checkout_ambiguous,
                }));
            }
        }
        Ok(None)
    }

    pub(super) fn compare_file(
        &self,
        path: &[u8],
        mode: Mode,
        id: ObjectId,
        work: &mut Work<'a>,
    ) -> TreeIndexResult<()> {
        let slot = self
            .find_path(path, work)?
            .map_err(|_| "staged-tree-mismatch")?;
        let entry = &self.entries[self.by_path[slot]];
        let expected_mode = match entry.class {
            TreeEntryClass::File => Mode::FILE,
            TreeEntryClass::Executable => Mode::FILE_EXECUTABLE,
            _ => return Err("staged-tree-mismatch"),
        };
        work.charge(path.len())?;
        if entry.path.as_ref() != path || entry.id != id || expected_mode != mode {
            return Err("staged-tree-mismatch");
        }
        Ok(())
    }

    pub(super) fn compare_special(
        &self,
        path: &[u8],
        kind: OpaqueKind,
        id: ObjectId,
        work: &mut Work<'a>,
    ) -> TreeIndexResult<()> {
        let slot = self
            .find_path(path, work)?
            .map_err(|_| "staged-tree-mismatch")?;
        let entry = &self.entries[self.by_path[slot]];
        work.charge(path.len())?;
        if entry.path.as_ref() != path || entry.class.opaque_kind() != Some(kind) || entry.id != id
        {
            return Err("staged-tree-mismatch");
        }
        Ok(())
    }

    pub(super) fn compare_staged_entry(
        &self,
        path: &[u8],
        mode: Mode,
        id: ObjectId,
        work: &mut Work<'a>,
    ) -> TreeIndexResult<()> {
        let expected = if mode == Mode::FILE {
            TreeEntryClass::File
        } else if mode == Mode::FILE_EXECUTABLE {
            TreeEntryClass::Executable
        } else if mode == Mode::SYMLINK {
            TreeEntryClass::Link
        } else if mode == Mode::COMMIT {
            TreeEntryClass::Gitlink
        } else {
            return Err("staged-tree-mismatch");
        };
        let slot = self
            .find_path(path, work)?
            .map_err(|_| "staged-tree-mismatch")?;
        let entry = &self.entries[self.by_path[slot]];
        work.charge(path.len())?;
        if entry.path.as_ref() != path || entry.class != expected || entry.id != id {
            return Err("staged-tree-mismatch");
        }
        Ok(())
    }

    pub(super) fn exact_file(
        &self,
        path: &[u8],
        work: &mut Work<'a>,
    ) -> TreeIndexResult<Option<TreeFile<'_>>> {
        let Ok(slot) = self.find_path(path, work)? else {
            return Ok(None);
        };
        let entry = &self.entries[self.by_path[slot]];
        work.charge(path.len())?;
        if entry.path.as_ref() != path || !entry.class.is_file() {
            return Ok(None);
        }
        Ok(Some(TreeFile {
            path: entry.path.as_ref(),
            id: entry.id,
            executable: entry.class == TreeEntryClass::Executable,
            checkout_ambiguous: entry.checkout_ambiguous,
        }))
    }

    fn find_path(&self, path: &[u8], work: &mut Work<'_>) -> TreeIndexResult<Result<usize, usize>> {
        self.search_path(path, folded_cmp, 1, work)
    }

    fn search_path(
        &self,
        path: &[u8],
        compare: fn(&[u8], &[u8]) -> Ordering,
        passes: usize,
        work: &mut Work<'_>,
    ) -> TreeIndexResult<Result<usize, usize>> {
        let comparisons = (usize::BITS - self.by_path.len().leading_zeros()) as usize + 1;
        work.charge(passes * comparisons * (path.len() + 1))?;
        Ok(self
            .by_path
            .binary_search_by(|index| compare(self.entries[*index].path.as_ref(), path)))
    }
}

pub(super) fn diff_path_cmp(left: &[u8], right: &[u8]) -> Ordering {
    folded_cmp(left, right).then_with(|| left.cmp(right))
}

pub(super) fn folded_cmp(left: &[u8], right: &[u8]) -> Ordering {
    left.iter()
        .map(u8::to_ascii_lowercase)
        .cmp(right.iter().map(u8::to_ascii_lowercase))
}

fn reserve<'a>(work: &mut Work<'a>, bytes: usize) -> TreeIndexResult<Reservation<'a>> {
    if work.read_limit(bytes, 0)? != bytes {
        return Err("memory-cap");
    }
    work.memory_budget()
        .reserve(bytes)
        .map_err(|_| "memory-cap")
}

pub(super) fn copy_path<'a>(
    prefix: &[u8],
    name: &[u8],
    work: &mut Work<'a>,
) -> TreeIndexResult<ReservedBytes<'a>> {
    let bytes = path_len(prefix, name);
    work.charge(bytes)?;
    let reservation = reserve(work, bytes)?;
    let mut path = Vec::new();
    path.try_reserve_exact(bytes).map_err(|_| "allocation")?;
    if path.capacity() != bytes {
        return Err("memory-cap");
    }
    path.extend_from_slice(prefix);
    if !prefix.is_empty() {
        path.push(b'/');
    }
    path.extend_from_slice(name);
    reservation.into_bytes(path).map_err(|_| "memory-cap")
}

fn path_len(prefix: &[u8], name: &[u8]) -> usize {
    prefix.len() + name.len() + usize::from(!prefix.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::change_evidence::buffer::MemoryBudget;
    use crate::change_evidence::decode::{DecodeError, decode_index};
    use gix::bstr::ByteSlice;
    use gix::hash::Kind::Sha1;
    use gix::objs::tree::{EntryKind, EntryMode};
    use std::sync::atomic::AtomicBool;
    use std::time::{Duration, Instant};

    fn test_oid() -> ObjectId {
        ObjectId::from_hex(b"1111111111111111111111111111111111111111").unwrap()
    }

    fn push_result(
        paths: TreePaths,
        decode: TreeDecodePolicy,
        mode: EntryMode,
        name: &[u8],
    ) -> (Result<(), &'static str>, bool, bool, usize, usize) {
        let interrupted = AtomicBool::new(false);
        let memory = MemoryBudget::new(1024 * 1024);
        let mut work = Work::new(
            Instant::now() + Duration::from_secs(30),
            &interrupted,
            1_000_000,
            &memory,
        );
        let mut walk = TreeIndexWalk::new(paths, decode, &mut work).unwrap();
        let id = test_oid();
        let entry = EntryRef {
            mode,
            filename: name.as_bstr(),
            oid: &id,
        };
        let result = walk.push(None, entry, &mut work);
        (
            result,
            walk.has_unsupported_checkout_path(),
            walk.has_opaque(),
            walk.files(),
            walk.opaque_count(),
        )
    }

    fn push_special_name(
        paths: TreePaths,
        decode: TreeDecodePolicy,
        name: &[u8],
    ) -> Result<(), &'static str> {
        push_result(paths, decode, EntryMode::from(EntryKind::Link), name).0
    }

    fn index_with_link(path: &[u8]) -> Vec<u8> {
        let mut index = b"DIRC".to_vec();
        index.extend_from_slice(&2u32.to_be_bytes());
        index.extend_from_slice(&1u32.to_be_bytes());
        let mut fixed = [0u8; 62];
        fixed[24..28].copy_from_slice(&0o120000u32.to_be_bytes());
        fixed[60..62].copy_from_slice(&(path.len().min(0x0fff) as u16).to_be_bytes());
        index.extend_from_slice(&fixed);
        index.extend_from_slice(path);
        index.push(0);
        let used = index.len() - 12;
        let padding = (8 - used % 8) % 8;
        index.resize(index.len() + padding, 0);
        let mut hasher = gix::hash::hasher(Sha1);
        hasher.update(&index);
        let checksum = hasher.try_finalize().unwrap();
        index.extend_from_slice(checksum.as_bytes());
        index
    }

    #[test]
    fn strict_and_proposal_walks_have_explicit_special_policy() {
        let (result, unsupported, has_opaque, files, opaque) = push_result(
            TreePaths::Strict,
            TreeDecodePolicy::OrdinaryAndSpecial,
            EntryMode::from(EntryKind::Link),
            b"link with space",
        );
        assert_eq!(result, Ok(()));
        assert!(!unsupported);
        assert!(has_opaque);
        assert_eq!((files, opaque), (0, 1));

        let (result, _, _, _, _) = push_result(
            TreePaths::ChangedFiles,
            TreeDecodePolicy::OrdinaryOnly,
            EntryMode::from(EntryKind::Commit),
            b"module",
        );
        assert_eq!(result, Err("unsupported-tree-mode"));

        let overlong = vec![b'a'; 256];
        for name in [
            b"bad\\name".as_slice(),
            b"bad\0name".as_slice(),
            overlong.as_slice(),
        ] {
            let (result, unsupported, has_opaque, files, opaque) = push_result(
                TreePaths::ChangedFiles,
                TreeDecodePolicy::OrdinaryAndSpecial,
                EntryMode::from(EntryKind::Link),
                name,
            );
            assert_eq!(result, Err("unsupported-tree-path"));
            assert!(!unsupported);
            assert!(!has_opaque);
            assert_eq!((files, opaque), (0, 0));
        }
        let (result, unsupported, has_opaque, _, _) = push_result(
            TreePaths::ChangedFiles,
            TreeDecodePolicy::OrdinaryAndSpecial,
            EntryMode::from(EntryKind::Commit),
            b"module",
        );
        assert_eq!(result, Ok(()));
        assert!(!unsupported);
        assert!(has_opaque);
    }

    #[test]
    fn special_walk_keeps_opaque_entries_out_of_file_iterators_and_diffs() {
        let interrupted = AtomicBool::new(false);
        let memory = MemoryBudget::new(1024 * 1024);
        let mut work = Work::new(
            Instant::now() + Duration::from_secs(30),
            &interrupted,
            1_000_000,
            &memory,
        );
        let mut walk = TreeIndexWalk::new(
            TreePaths::Strict,
            TreeDecodePolicy::OrdinaryAndSpecial,
            &mut work,
        )
        .unwrap();
        let id = test_oid();
        for (mode, name) in [
            (EntryKind::Blob, b"file".as_slice()),
            (EntryKind::Link, b"link".as_slice()),
            (EntryKind::Commit, b"module".as_slice()),
        ] {
            let entry = EntryRef {
                mode: EntryMode::from(mode),
                filename: name.as_bstr(),
                oid: &id,
            };
            walk.push(None, entry, &mut work).unwrap();
        }
        assert_eq!(walk.files(), 1);
        assert_eq!(walk.opaque_count(), 2);
        assert_eq!(walk.directory_count(), 0);
        assert!(walk.has_opaque());
        assert_eq!(walk.tracked_files().count(), 1);
        assert_eq!(walk.files_in_path_order(&mut work).unwrap().count(), 1);
        assert!(walk.exact_file(b"link", &mut work).unwrap().is_none());
        for (path, kind) in [
            (b"link".as_slice(), Some(OpaqueKind::Link)),
            (b"module", Some(OpaqueKind::Gitlink)),
            (b"file", None),
            (b"LINK", None),
            (b"missing", None),
        ] {
            assert_eq!(walk.opaque_kind(path, &mut work), Ok(kind));
        }
        assert!(walk.has_opaque_descendant(b""));
        let entries: Vec<_> = walk
            .diff_entries_in_path_order(&mut work)
            .unwrap()
            .collect();
        assert_eq!(entries.len(), 3);
        assert!(matches!(&entries[0], OrderedEntry::File(_)));
        assert!(matches!(
            &entries[1],
            OrderedEntry::Opaque {
                kind: OpaqueKind::Link,
                ..
            }
        ));
        assert!(matches!(
            &entries[2],
            OrderedEntry::Opaque {
                kind: OpaqueKind::Gitlink,
                ..
            }
        ));
        let mut cursor = 0;
        assert!(walk.next_tree(&mut cursor, &mut work).unwrap().is_none());
        let collected =
            crate::change_evidence::opaque::OpaqueEntries::from_walk(&walk, &mut work).unwrap();
        assert_eq!(collected.len(), 2);
        assert_eq!(collected.exact_kind(b"link"), Some(OpaqueKind::Link));
        assert_eq!(collected.exact_kind(b"module"), Some(OpaqueKind::Gitlink));
        assert_eq!(
            walk.compare_special(b"link", OpaqueKind::Link, id, &mut work),
            Ok(())
        );
        assert_eq!(
            walk.compare_staged_entry(b"link", Mode::SYMLINK, id, &mut work),
            Ok(())
        );
        assert_eq!(
            walk.compare_staged_entry(b"link", Mode::FILE, id, &mut work),
            Err("staged-tree-mismatch")
        );
        assert_eq!(
            walk.compare_staged_entry(b"module", Mode::COMMIT, id, &mut work),
            Ok(())
        );
    }

    #[test]
    fn special_path_validation_identical_in_strict_changed_files_and_staged_index_walks() {
        let overlong_component = vec![b'a'; 256];
        let non_utf8: &[u8] = &[0xff];
        for path in [
            b".".as_slice(),
            b"..".as_slice(),
            b"bad\\name".as_slice(),
            b".ledgerful/config.toml".as_slice(),
            overlong_component.as_slice(),
            non_utf8,
        ] {
            assert_eq!(
                push_special_name(
                    TreePaths::Strict,
                    TreeDecodePolicy::OrdinaryAndSpecial,
                    path
                ),
                Err("unsupported-tree-path"),
                "path={path:?}"
            );
            assert_eq!(
                push_special_name(
                    TreePaths::ChangedFiles,
                    TreeDecodePolicy::OrdinaryAndSpecial,
                    path
                ),
                Err("unsupported-tree-path"),
                "path={path:?}"
            );
            let index = index_with_link(path);
            assert!(matches!(
                decode_index(&index, 4096, 10),
                Err(DecodeError::IndexUnsupported)
            ));
        }

        for paths in [TreePaths::Strict, TreePaths::ChangedFiles] {
            let interrupted = AtomicBool::new(false);
            let memory = MemoryBudget::new(1024 * 1024);
            let mut work = Work::new(
                Instant::now() + Duration::from_secs(30),
                &interrupted,
                1_000_000,
                &memory,
            );
            let mut walk =
                TreeIndexWalk::new(paths, TreeDecodePolicy::OrdinaryAndSpecial, &mut work).unwrap();
            let prefix = copy_path(&[], &vec![b'a'; MAX_PATH_BYTES], &mut work).unwrap();
            let parent = PendingTree {
                path: prefix,
                depth: 1,
                id: test_oid(),
                checkout_ambiguous: false,
            };
            let id = test_oid();
            let entry = EntryRef {
                mode: EntryMode::from(EntryKind::Link),
                filename: b"x".as_bstr(),
                oid: &id,
            };
            assert_eq!(
                walk.push(Some(&parent), entry, &mut work),
                Err("tree-path-cap")
            );
            assert!(!walk.has_unsupported_checkout_path());
        }
        let long_path = vec![b'a'; MAX_PATH_BYTES + 1];
        let index = index_with_link(&long_path);
        assert!(matches!(
            decode_index(&index, 2 * MAX_PATH_BYTES, 10),
            Err(DecodeError::IndexUnsupported)
        ));
    }
}
