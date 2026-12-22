//! Private streamed fingerprint for one completed inventory and its local ignore policy.
use super::contained::Identity;
use super::inventory::{InventoryError, InventoryPass, reason};
use super::pack::Work;
use super::witness_stream::WitnessStream;
use gix::ObjectId;

const DOMAIN: &[u8] = b"ledgerful/change-evidence/inventory-transcript/v1\0";
type TranscriptResult<T> = Result<T, InventoryError>;

#[derive(Debug, Eq, PartialEq)]
pub(crate) struct InventoryWitness([u8; 32]);

impl InventoryWitness {
    pub(crate) fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

#[derive(Debug, Eq, PartialEq)]
pub(crate) struct ObservedInventory {
    pub(crate) counts: InventoryPass,
    pub(crate) witness: InventoryWitness,
}

pub(super) struct InventoryTranscript(WitnessStream);

#[derive(Clone, Copy)]
#[repr(u8)]
pub(super) enum RowRole {
    GitDirectory = 1,
    StateDirectory = 2,
    TrackedFile = 3,
    VisibleUntrackedFile = 4,
    IgnoredUntrackedFile = 5,
    TrackedDirectory = 6,
    VisibleUntrackedDirectory = 7,
    PrunedTrackedDirectory = 8,
    PrunedUntrackedDirectory = 9,
    TrackedLink = 10,
    TrackedGitlink = 11,
}

#[repr(u8)]
enum Record {
    Start = 1,
    Policy = 2,
    Directory = 3,
    Row = 4,
    DirectoryEnd = 5,
    Complete = 6,
}

impl InventoryTranscript {
    pub(super) fn new(work: &mut Work<'_>) -> TranscriptResult<Self> {
        WitnessStream::new(DOMAIN, work).map(Self).map_err(reason)
    }

    pub(super) fn start(
        &mut self,
        tree: ObjectId,
        config: &[u8],
        ignore_case: Option<bool>,
        work: &mut Work<'_>,
    ) -> TranscriptResult<()> {
        let platform = if cfg!(windows) { 1 } else { 2 };
        let case = match ignore_case {
            None => 0,
            Some(false) => 1,
            Some(true) => 2,
        };
        self.record(
            Record::Start,
            &[&[platform], tree.as_bytes(), &[case], config],
            work,
        )
    }

    pub(super) fn policy(
        &mut self,
        directory: &[u8],
        source: &[u8],
        raw: Option<&[u8]>,
        identity: Option<Identity>,
        work: &mut Work<'_>,
    ) -> TranscriptResult<()> {
        let presence = [u8::from(raw.is_some())];
        let id = identity.map(Identity::inventory_bytes);
        self.record(
            Record::Policy,
            &[
                directory,
                source,
                &presence,
                id.as_ref().map_or(&[], <[u8; 24]>::as_slice),
                raw.unwrap_or_default(),
            ],
            work,
        )
    }

    pub(super) fn directory(
        &mut self,
        path: &[u8],
        identity: Identity,
        work: &mut Work<'_>,
    ) -> TranscriptResult<()> {
        self.record(
            Record::Directory,
            &[path, &identity.inventory_bytes()],
            work,
        )
    }

    pub(super) fn row(
        &mut self,
        name: &[u8],
        role: RowRole,
        identity: Identity,
        work: &mut Work<'_>,
    ) -> TranscriptResult<()> {
        self.record(
            Record::Row,
            &[name, &[role as u8], &identity.inventory_bytes()],
            work,
        )
    }

    pub(super) fn directory_end(
        &mut self,
        entries: usize,
        work: &mut Work<'_>,
    ) -> TranscriptResult<()> {
        self.record(
            Record::DirectoryEnd,
            &[&(entries as u64).to_be_bytes()],
            work,
        )
    }

    pub(super) fn complete(
        mut self,
        counts: InventoryPass,
        work: &mut Work<'_>,
    ) -> TranscriptResult<ObservedInventory> {
        let visited = (counts.directories_visited as u64).to_be_bytes();
        let pruned = (counts.directories_pruned as u64).to_be_bytes();
        let entries = (counts.entries_observed as u64).to_be_bytes();
        let untracked = (counts.untracked_files as u64).to_be_bytes();
        self.record(
            Record::Complete,
            &[&visited, &pruned, &entries, &untracked],
            work,
        )?;
        let witness = InventoryWitness(self.0.finish(work).map_err(reason)?);
        Ok(ObservedInventory { counts, witness })
    }

    fn record(
        &mut self,
        tag: Record,
        fields: &[&[u8]],
        work: &mut Work<'_>,
    ) -> TranscriptResult<()> {
        self.0.record(tag as u8, fields, work).map_err(reason)
    }
}

#[cfg(all(test, any(windows, target_os = "linux")))]
mod tests {
    use super::*;
    use crate::change_evidence::buffer::MemoryBudget;
    use std::sync::atomic::AtomicBool;
    use std::time::{Duration, Instant};

    fn identity(volume: u64, file: u128) -> Identity {
        #[cfg(target_os = "linux")]
        {
            Identity::from_linux_file_id(volume, u64::try_from(file).expect("fixture inode"))
        }
        #[cfg(windows)]
        {
            Identity::from_windows_file_id(volume, file.to_le_bytes())
        }
    }

    fn frame(bytes: &mut Vec<u8>, tag: u8, fields: &[&[u8]]) {
        bytes.push(tag);
        bytes.push(u8::try_from(fields.len()).expect("fixture field count"));
        for field in fields {
            bytes.extend_from_slice(&(field.len() as u64).to_be_bytes());
            bytes.extend_from_slice(field);
        }
    }

    #[test]
    fn ordinary_inventory_transcript_bytes_match_unchanged_encoder() {
        let interrupted = AtomicBool::new(false);
        let memory = MemoryBudget::new(1024 * 1024);
        let mut work = Work::new(
            Instant::now() + Duration::from_secs(30),
            &interrupted,
            1_000_000,
            &memory,
        );
        let tree = ObjectId::from_hex(b"1111111111111111111111111111111111111111").expect("oid");
        let mut transcript = InventoryTranscript::new(&mut work).expect("transcript");
        transcript
            .start(tree, b"[index]\n", Some(false), &mut work)
            .expect("start");
        transcript
            .policy(
                b"",
                b".gitignore",
                Some(b"*.tmp\n"),
                Some(identity(1, 2)),
                &mut work,
            )
            .expect("policy");
        transcript
            .directory(b"src", identity(1, 3), &mut work)
            .expect("directory");
        transcript
            .row(b"main.rs", RowRole::TrackedFile, identity(1, 4), &mut work)
            .expect("tracked file");
        transcript
            .row(
                b"ignored.rs",
                RowRole::IgnoredUntrackedFile,
                identity(1, 5),
                &mut work,
            )
            .expect("ignored file");
        transcript
            .row(
                b"untracked.rs",
                RowRole::VisibleUntrackedFile,
                identity(1, 6),
                &mut work,
            )
            .expect("untracked file");
        transcript
            .row(
                b"seen-dir",
                RowRole::TrackedDirectory,
                identity(1, 7),
                &mut work,
            )
            .expect("tracked directory");
        transcript
            .row(
                b"untracked-dir",
                RowRole::VisibleUntrackedDirectory,
                identity(1, 8),
                &mut work,
            )
            .expect("untracked directory");
        transcript
            .row(
                b"pruned-tracked",
                RowRole::PrunedTrackedDirectory,
                identity(1, 9),
                &mut work,
            )
            .expect("pruned tracked directory");
        transcript
            .row(
                b"pruned-untracked",
                RowRole::PrunedUntrackedDirectory,
                identity(1, 10),
                &mut work,
            )
            .expect("pruned untracked directory");
        transcript
            .row(b".git", RowRole::GitDirectory, identity(1, 11), &mut work)
            .expect("git directory");
        transcript
            .row(
                b".ledgerful",
                RowRole::StateDirectory,
                identity(1, 12),
                &mut work,
            )
            .expect("state directory");
        transcript
            .directory_end(10, &mut work)
            .expect("directory end");
        let counts = InventoryPass {
            directories_visited: 1,
            directories_pruned: 0,
            entries_observed: 10,
            untracked_files: 1,
        };
        let observed = transcript.complete(counts, &mut work).expect("complete");

        let platform = if cfg!(windows) { 1u8 } else { 2u8 };
        let mut expected = DOMAIN.to_vec();
        frame(
            &mut expected,
            1,
            &[&[platform], tree.as_bytes(), &[1], b"[index]\n"],
        );
        frame(
            &mut expected,
            2,
            &[
                b"",
                b".gitignore",
                &[1],
                &identity(1, 2).inventory_bytes(),
                b"*.tmp\n",
            ],
        );
        frame(
            &mut expected,
            3,
            &[b"src", &identity(1, 3).inventory_bytes()],
        );
        let ordinary_rows = [
            (b"main.rs".as_slice(), 3u8, 4u128),
            (b"ignored.rs".as_slice(), 5u8, 5u128),
            (b"untracked.rs".as_slice(), 4u8, 6u128),
            (b"seen-dir".as_slice(), 6u8, 7u128),
            (b"untracked-dir".as_slice(), 7u8, 8u128),
            (b"pruned-tracked".as_slice(), 8u8, 9u128),
            (b"pruned-untracked".as_slice(), 9u8, 10u128),
            (b".git".as_slice(), 1u8, 11u128),
            (b".ledgerful".as_slice(), 2u8, 12u128),
        ];
        for (name, role, file) in ordinary_rows {
            frame(
                &mut expected,
                4,
                &[name, &[role], &identity(1, file).inventory_bytes()],
            );
        }
        frame(&mut expected, 5, &[&10u64.to_be_bytes()]);
        frame(
            &mut expected,
            6,
            &[
                &1u64.to_be_bytes(),
                &0u64.to_be_bytes(),
                &10u64.to_be_bytes(),
                &1u64.to_be_bytes(),
            ],
        );
        assert_eq!(
            observed.witness.as_bytes(),
            blake3::hash(expected.as_slice()).as_bytes(),
            "ordinary inventory transcript bytes changed"
        );
        assert_eq!(RowRole::TrackedLink as u8, 10);
        assert_eq!(RowRole::TrackedGitlink as u8, 11);
    }
}
