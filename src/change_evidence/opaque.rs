//! Exact-mode opaque tree entries and their deterministic commitment basis.
use super::pack::Work;
use super::pack_store::PackResult;
use super::tree_index::{MAX_COMPONENT_BYTES, MAX_PATH_BYTES, TreeIndexResult, TreeIndexWalk};
use gix::ObjectId;
use gix::validate::path::{component, component::Options};
use std::mem::size_of;

pub(crate) const OPAQUE_POLICY_VERSION: u32 = 1;
const OPAQUE_COMMITMENT_DOMAIN: &[u8] = b"ledgerful/change-evidence/opaque-tree-entries/v1\0";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum OpaqueKind {
    Link,
    Gitlink,
}

impl OpaqueKind {
    pub(crate) const fn raw_mode(self) -> u32 {
        match self {
            Self::Link => 0o120000,
            Self::Gitlink => 0o160000,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum TreeEntryClass {
    Directory,
    File,
    Executable,
    Link,
    Gitlink,
}

impl TreeEntryClass {
    pub(crate) const fn is_directory(self) -> bool {
        matches!(self, Self::Directory)
    }

    pub(crate) const fn is_file(self) -> bool {
        matches!(self, Self::File | Self::Executable)
    }

    pub(crate) const fn is_opaque(self) -> bool {
        matches!(self, Self::Link | Self::Gitlink)
    }

    pub(crate) const fn opaque_kind(self) -> Option<OpaqueKind> {
        match self {
            Self::Link => Some(OpaqueKind::Link),
            Self::Gitlink => Some(OpaqueKind::Gitlink),
            _ => None,
        }
    }
}

pub(crate) fn classify_mode(
    mode: gix::objs::tree::EntryMode,
) -> Result<TreeEntryClass, &'static str> {
    match mode.value() {
        0o40000 => Ok(TreeEntryClass::Directory),
        0o100644 => Ok(TreeEntryClass::File),
        0o100755 => Ok(TreeEntryClass::Executable),
        0o120000 => Ok(TreeEntryClass::Link),
        0o160000 => Ok(TreeEntryClass::Gitlink),
        _ => Err("unsupported-tree-mode"),
    }
}

pub(crate) fn safe_opaque_component(name: &[u8]) -> bool {
    !name.is_empty()
        && name.len() <= MAX_COMPONENT_BYTES
        && name != b"."
        && name != b".."
        && !name.eq_ignore_ascii_case(b".ledgerful")
        && !name.iter().any(|byte| matches!(*byte, b'/' | b'\\' | 0))
        && std::str::from_utf8(name).is_ok()
        && component(name.into(), None, Options::default()).is_ok()
}

pub(crate) fn validate_opaque_path(path: &[u8]) -> TreeIndexResult<()> {
    if path.is_empty() || path.len() > MAX_PATH_BYTES {
        return Err("tree-path-cap");
    }
    if std::str::from_utf8(path).is_err()
        || !path.split(|byte| *byte == b'/').all(safe_opaque_component)
    {
        return Err("unsupported-tree-path");
    }
    Ok(())
}

/// Names a file that decides policy. Case is ignored, because a lookup of
/// `.gitattributes` finds `.GITATTRIBUTES` on a case-insensitive filesystem.
pub(crate) fn is_policy_config_path(path: &[u8]) -> bool {
    path.eq_ignore_ascii_case(b".ledgerful/config.toml")
        || path.split(|byte| *byte == b'/').any(|name| {
            [b".ignore".as_slice(), b".gitignore", b".gitattributes"]
                .iter()
                .any(|policy| name.eq_ignore_ascii_case(policy))
        })
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct OpaqueEntry {
    pub(super) path: Vec<u8>,
    pub(super) kind: OpaqueKind,
    pub(super) id: ObjectId,
}

impl OpaqueEntry {
    pub(crate) fn path(&self) -> &[u8] {
        &self.path
    }

    pub(crate) fn kind(&self) -> OpaqueKind {
        self.kind
    }

    pub(crate) fn id(&self) -> ObjectId {
        self.id
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct OpaqueCommitment([u8; 32]);

impl OpaqueCommitment {
    pub(crate) const fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }

    pub(crate) const fn into_bytes(self) -> [u8; 32] {
        self.0
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct OpaqueEntries {
    entries: Vec<OpaqueEntry>,
}

impl OpaqueEntries {
    pub(super) fn from_walk(walk: &TreeIndexWalk<'_>, work: &mut Work<'_>) -> PackResult<Self> {
        let count = walk.opaque_count();
        let mut path_bytes = 0usize;
        for (path, _, _) in walk.opaque_entries() {
            path_bytes = path_bytes
                .checked_add(path.len())
                .ok_or("opaque-entry-cap")?;
        }
        let bytes = count
            .checked_mul(size_of::<OpaqueEntry>())
            .and_then(|bytes| bytes.checked_add(path_bytes))
            .ok_or("opaque-entry-cap")?;
        work.reserve(bytes, 0)?;
        work.charge(bytes)?;
        let mut entries = Vec::new();
        entries.try_reserve_exact(count).map_err(|_| "allocation")?;
        for (path, kind, id) in walk.opaque_entries() {
            let mut owned = Vec::new();
            owned
                .try_reserve_exact(path.len())
                .map_err(|_| "allocation")?;
            owned.extend_from_slice(path);
            entries.push(OpaqueEntry {
                path: owned,
                kind,
                id,
            });
        }
        entries.sort_by(|left, right| left.path.cmp(&right.path));
        if entries.windows(2).any(|pair| pair[0].path == pair[1].path) {
            return Err("opaque-duplicate-path");
        }
        work.charge(0)?;
        Ok(Self { entries })
    }

    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub(crate) fn entries(&self) -> &[OpaqueEntry] {
        &self.entries
    }

    pub(crate) fn has_policy_input(&self) -> bool {
        self.entries
            .iter()
            .any(|entry| is_policy_config_path(&entry.path))
    }

    pub(crate) fn exact_entry(&self, path: &[u8]) -> Option<&OpaqueEntry> {
        self.entries
            .binary_search_by(|entry| entry.path.as_slice().cmp(path))
            .ok()
            .map(|index| &self.entries[index])
    }

    #[cfg(test)]
    pub(crate) fn exact_kind(&self, path: &[u8]) -> Option<OpaqueKind> {
        self.exact_entry(path).map(OpaqueEntry::kind)
    }

    pub(crate) fn has_descendant(&self, directory: &[u8]) -> bool {
        self.entries.iter().any(|entry| {
            if directory.is_empty() {
                return true;
            }
            entry.path.len() > directory.len()
                && entry.path.starts_with(directory)
                && entry.path.get(directory.len()) == Some(&b'/')
        })
    }

    pub(crate) fn commitment(&self, base: ObjectId, tree: ObjectId) -> OpaqueCommitment {
        let mut hasher = blake3::Hasher::new();
        hasher.update(OPAQUE_COMMITMENT_DOMAIN);
        hasher.update(&OPAQUE_POLICY_VERSION.to_be_bytes());
        hasher.update(base.as_bytes());
        hasher.update(tree.as_bytes());
        hasher.update(&(self.entries.len() as u64).to_be_bytes());
        for entry in &self.entries {
            hasher.update(&(entry.path.len() as u64).to_be_bytes());
            hasher.update(&entry.path);
            hasher.update(&entry.kind.raw_mode().to_be_bytes());
            hasher.update(entry.id.as_bytes());
        }
        OpaqueCommitment(*hasher.finalize().as_bytes())
    }

    pub(crate) fn evidence(&self, base: ObjectId, tree: ObjectId) -> AttestationEvidence {
        if self.is_empty() {
            AttestationEvidence::Ordinary
        } else {
            AttestationEvidence::Opaque {
                base,
                tree,
                count: self.len(),
                commitment: self.commitment(base, tree).into_bytes(),
            }
        }
    }

    /// Build a synthetic opaque set for defensive refusal tests only; production
    /// sets always come from `from_walk` over a verified strict tree walk.
    #[cfg(all(test, any(windows, target_os = "linux")))]
    pub(crate) fn test_entries(items: &[(&[u8], OpaqueKind, ObjectId)]) -> Self {
        let mut entries: Vec<_> = items
            .iter()
            .map(|(path, kind, id)| OpaqueEntry {
                path: path.to_vec(),
                kind: *kind,
                id: *id,
            })
            .collect();
        entries.sort_by(|left, right| left.path.cmp(&right.path));
        Self { entries }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum AttestationEvidence {
    Ordinary,
    Opaque {
        base: ObjectId,
        tree: ObjectId,
        count: usize,
        commitment: [u8; 32],
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    fn oid(hex: &[u8]) -> ObjectId {
        ObjectId::from_hex(hex).unwrap()
    }

    fn entries(items: &[(&[u8], OpaqueKind, ObjectId)]) -> OpaqueEntries {
        let mut entries: Vec<_> = items
            .iter()
            .map(|(path, kind, id)| OpaqueEntry {
                path: path.to_vec(),
                kind: *kind,
                id: *id,
            })
            .collect();
        entries.sort_by(|left, right| left.path.cmp(&right.path));
        OpaqueEntries { entries }
    }

    #[test]
    fn opaque_entries_are_sorted_and_commit_deterministically() {
        let base = oid(b"1111111111111111111111111111111111111111");
        let tree = oid(b"2222222222222222222222222222222222222222");
        let first = oid(b"3333333333333333333333333333333333333333");
        let second = oid(b"4444444444444444444444444444444444444444");
        let ordered = entries(&[
            (b"links/a".as_slice(), OpaqueKind::Link, first),
            (b"modules/b".as_slice(), OpaqueKind::Gitlink, second),
        ]);
        let reversed = entries(&[
            (b"modules/b".as_slice(), OpaqueKind::Gitlink, second),
            (b"links/a".as_slice(), OpaqueKind::Link, first),
        ]);
        assert_eq!(ordered, reversed);
        assert_eq!(
            ordered.commitment(base, tree),
            reversed.commitment(base, tree)
        );
        assert_eq!(ordered.len(), 2);
        assert!(!ordered.is_empty());
        assert_eq!(ordered.exact_kind(b"links/a"), Some(OpaqueKind::Link));
        assert_eq!(ordered.exact_kind(b"modules/b"), Some(OpaqueKind::Gitlink));
        assert_eq!(ordered.exact_kind(b"missing"), None);
        assert!(ordered.has_descendant(b"links"));
        assert!(!ordered.has_descendant(b"link"));
        assert!(matches!(
            ordered.evidence(base, tree),
            AttestationEvidence::Opaque { count: 2, .. }
        ));
        assert_eq!(
            entries(&[]).evidence(base, tree),
            AttestationEvidence::Ordinary
        );
    }

    #[test]
    fn opaque_commitment_binds_every_input_field() {
        let base = oid(b"1111111111111111111111111111111111111111");
        let tree = oid(b"2222222222222222222222222222222222222222");
        let other_base = oid(b"5555555555555555555555555555555555555555");
        let other_tree = oid(b"6666666666666666666666666666666666666666");
        let first = oid(b"3333333333333333333333333333333333333333");
        let second = oid(b"4444444444444444444444444444444444444444");
        let baseline = entries(&[(b"links/a".as_slice(), OpaqueKind::Link, first)]);
        let digest = baseline.commitment(base, tree);

        assert_ne!(digest, baseline.commitment(other_base, tree));
        assert_ne!(digest, baseline.commitment(base, other_tree));
        assert_ne!(
            digest,
            entries(&[(b"links/a".as_slice(), OpaqueKind::Gitlink, first)]).commitment(base, tree)
        );
        assert_ne!(
            digest,
            entries(&[(b"links/a".as_slice(), OpaqueKind::Link, second)]).commitment(base, tree)
        );
        assert_ne!(
            digest,
            entries(&[(b"links/b".as_slice(), OpaqueKind::Link, first)]).commitment(base, tree)
        );
        assert_ne!(
            digest,
            entries(&[
                (b"links/a".as_slice(), OpaqueKind::Link, first),
                (b"links/b".as_slice(), OpaqueKind::Link, first),
            ])
            .commitment(base, tree)
        );
        assert_eq!(digest, baseline.commitment(base, tree));
    }
}
