//! Whether the call graph of the index is of the commit that is examined (0893).

use crate::git::repo::open_repo;
use crate::index::resolve::file_family;
use crate::index::surface_freshness::{
    COMPARED_HEAD_UNKNOWN, INDEX_HEAD_UNKNOWN, REFRESH_INDEX_INCREMENTAL, SurfaceFreshness,
    SurfaceFreshnessSource, SurfaceFreshnessStatus, read_indexed_head,
};
use rusqlite::Connection;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

/// How the commit of the index relates to the compared commit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GraphCommit {
    Same,
    /// The commits differ, but no file from which calls are read does.
    OnlyOtherFiles,
    /// `files` files from which calls are read differ.
    Differs {
        files: usize,
    },
    /// Git does not know one of the two commits.
    UnknownCommit,
    /// The index or the run has no commit.
    NotRecorded,
}

/// Compare the commit of the index with `compared`. Git is not asked when the
/// two are equal.
pub fn compare_commits(root: &Path, indexed: Option<&str>, compared: Option<&str>) -> GraphCommit {
    let (Some(indexed), Some(compared)) = (indexed, compared) else {
        return GraphCommit::NotRecorded;
    };
    if indexed.is_empty() || compared.is_empty() {
        return GraphCommit::NotRecorded;
    }
    if indexed == compared {
        return GraphCommit::Same;
    }
    match code_files_between(root, indexed, compared) {
        Some(0) => GraphCommit::OnlyOtherFiles,
        Some(files) => GraphCommit::Differs { files },
        None => GraphCommit::UnknownCommit,
    }
}

fn tree_id(repo: &gix::Repository, commit: &str) -> Option<gix::ObjectId> {
    let spec = format!("{commit}^{{commit}}");
    let id = repo.rev_parse_single(spec.as_str()).ok()?;
    Some(id.object().ok()?.peel_to_tree().ok()?.id)
}

/// Added, modified, deleted and renamed files of a language from which calls are
/// read. A rename counts once. `None` when the commits cannot be compared.
fn code_files_between(root: &Path, indexed: &str, compared: &str) -> Option<usize> {
    use gix::object::tree::diff::ChangeDetached;

    let repo = open_repo(root).ok()?;
    let old = repo.find_tree(tree_id(&repo, indexed)?).ok()?;
    let new = repo.find_tree(tree_id(&repo, compared)?).ok()?;
    let changes = repo.diff_tree_to_tree(Some(&old), Some(&new), None).ok()?;
    let is_code = |path: &[u8]| file_family(&String::from_utf8_lossy(path)).is_some();
    let code = changes.iter().filter(|change| match change {
        ChangeDetached::Addition {
            location,
            entry_mode,
            ..
        }
        | ChangeDetached::Deletion {
            location,
            entry_mode,
            ..
        }
        | ChangeDetached::Modification {
            location,
            entry_mode,
            ..
        } => !entry_mode.is_tree() && is_code(location),
        ChangeDetached::Rewrite {
            location,
            source_location,
            entry_mode,
            ..
        } => !entry_mode.is_tree() && (is_code(location) || is_code(source_location)),
    });
    Some(code.count())
}

/// The call graph of the index against the commit that a run examines.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallGraphCommit {
    pub answer: GraphCommit,
    pub indexed: Option<String>,
    pub compared: Option<String>,
}

impl CallGraphCommit {
    /// `None` when the index holds no call: there is nothing to be out of date.
    pub fn of_index(conn: &Connection, root: &Path, compared: Option<&str>) -> Option<Self> {
        let holds_rows = |table: &str| {
            conn.query_row(
                &format!("SELECT EXISTS(SELECT 1 FROM {table})"),
                [],
                |row| row.get::<_, bool>(0),
            )
            .unwrap_or(false)
        };
        if !holds_rows("structural_edges") && !holds_rows("file_uses") {
            return None;
        }
        let indexed = read_indexed_head(conn).filter(|head| !head.is_empty());
        let compared = compared.filter(|head| !head.is_empty());
        Some(Self {
            answer: compare_commits(root, indexed.as_deref(), compared),
            compared: compared.map(str::to_string),
            indexed,
        })
    }

    pub fn is_stale(&self) -> bool {
        matches!(
            self.answer,
            GraphCommit::Differs { .. } | GraphCommit::UnknownCommit
        )
    }

    /// The `calls` row of `freshness[]`.
    pub fn row(&self) -> SurfaceFreshness {
        let indexed = short(self.indexed.as_deref());
        let compared = short(self.compared.as_deref());
        let reason = match self.answer {
            GraphCommit::Same => "calls match compared head".to_string(),
            GraphCommit::OnlyOtherFiles => {
                "no file with code differs between index head and compared head".to_string()
            }
            GraphCommit::Differs { files } => format!(
                "{} between index head {indexed} and compared head {compared}",
                differing(files)
            ),
            GraphCommit::UnknownCommit => format!(
                "git cannot compare index head {indexed} with compared head {compared}: it does not know both commits"
            ),
            GraphCommit::NotRecorded if self.indexed.is_none() => INDEX_HEAD_UNKNOWN.to_string(),
            GraphCommit::NotRecorded => COMPARED_HEAD_UNKNOWN.to_string(),
        };
        let stale = self.is_stale();
        SurfaceFreshness {
            id: "calls".into(),
            status: if stale {
                SurfaceFreshnessStatus::Stale
            } else {
                SurfaceFreshnessStatus::Available
            },
            source: SurfaceFreshnessSource::IndexHead,
            reason,
            refresh: stale.then(|| REFRESH_INDEX_INCREMENTAL.to_string()),
            indexed_head: self.indexed.clone(),
            compared_head: self.compared.clone(),
        }
    }

    /// One sentence for a stale graph, and one more when `left_out` caller files
    /// were left out. `None` when the graph is not stale.
    pub fn warning(&self, left_out: usize) -> Option<String> {
        let indexed = short(self.indexed.as_deref());
        let found = match self.answer {
            GraphCommit::Differs { files } => format!(
                "{WARNING_START} {indexed}; {} at the commit examined, so callers can be missing or out of date.",
                differing(files)
            ),
            GraphCommit::UnknownCommit => format!(
                "{WARNING_START} {indexed}; git cannot compare it with the commit examined, so callers can be missing or out of date."
            ),
            GraphCommit::Same | GraphCommit::OnlyOtherFiles | GraphCommit::NotRecorded => {
                return None;
            }
        };
        let dropped = match left_out {
            0 => String::new(),
            1 => " 1 caller file that does not exist here was left out.".to_string(),
            n => format!(" {n} caller files that do not exist here were left out."),
        };
        Some(format!("{found} Run {REFRESH_INDEX_INCREMENTAL}.{dropped}"))
    }
}

/// How [`CallGraphCommit::warning`] begins.
pub(crate) const WARNING_START: &str = "The call graph was built at";

fn short(commit: Option<&str>) -> &str {
    let commit = commit.unwrap_or("unknown");
    commit.get(..8).unwrap_or(commit)
}

fn differing(files: usize) -> String {
    if files == 1 {
        "1 code file differs".to_string()
    } else {
        format!("{files} code files differ")
    }
}

/// Which caller files exist. Only a stale graph is checked: a graph of the
/// examined commit names no other files, and a sparse checkout is no error.
pub(crate) struct CallerFiles {
    check: Option<Lookup>,
    left_out: BTreeSet<String>,
}

struct Lookup {
    /// Paths that the change deletes or renames away.
    of_change: BTreeSet<String>,
    place: Place,
}

enum Place {
    Disk(PathBuf),
    /// The tree of a compared commit that is not checked out.
    Tree(Box<gix::Repository>, gix::ObjectId),
}

impl CallerFiles {
    /// Every file counts as there.
    pub(crate) fn unchecked() -> Self {
        Self {
            check: None,
            left_out: BTreeSet::new(),
        }
    }

    /// `of_change` are the paths that the change deletes or renames away.
    pub(crate) fn new(
        graph: Option<&CallGraphCommit>,
        root: &Path,
        of_change: BTreeSet<String>,
    ) -> Self {
        let mut files = Self::unchecked();
        let Some(graph) = graph.filter(|graph| graph.is_stale()) else {
            return files;
        };
        let Ok(repo) = open_repo(root) else {
            return files;
        };
        let head = repo.head_id().ok().map(|id| id.detach().to_string());
        let of_other_commit = graph
            .compared
            .as_deref()
            .filter(|compared| head.as_deref() != Some(*compared))
            .and_then(|compared| tree_id(&repo, compared));
        let place = match of_other_commit {
            Some(tree) => Place::Tree(Box::new(repo), tree),
            None => Place::Disk(
                repo.workdir()
                    .map_or_else(|| root.to_path_buf(), Path::to_path_buf),
            ),
        };
        files.check = Some(Lookup { of_change, place });
        files
    }

    /// Whether the caller file `path` is listed. One that is not is counted.
    pub(crate) fn keeps(&mut self, path: &str) -> bool {
        let Some(lookup) = &self.check else {
            return true;
        };
        if lookup.of_change.contains(path) {
            return true;
        }
        let there = match &lookup.place {
            Place::Disk(root) => root.join(path).symlink_metadata().is_ok(),
            Place::Tree(repo, tree) => repo
                .find_tree(*tree)
                .ok()
                .is_none_or(|tree| !matches!(tree.lookup_entry_by_path(path), Ok(None))),
        };
        if !there {
            self.left_out.insert(path.to_string());
        }
        there
    }

    pub(crate) fn left_out(&self) -> usize {
        self.left_out.len()
    }
}

#[cfg(test)]
#[allow(non_snake_case)] // project test naming: feature__condition__expected
mod tests {
    use super::*;
    use std::process::Command;

    fn git(root: &Path, args: &[&str]) -> String {
        let output = Command::new("git")
            .args(["-c", "user.email=t@t.invalid", "-c", "user.name=t"])
            .args(["-c", "core.autocrlf=false", "-c", "commit.gpgsign=false"])
            .args(args)
            .current_dir(root)
            .output()
            .expect("git runs");
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }

    fn commit(root: &Path, path: &str, content: Option<&str>) -> String {
        match content {
            Some(content) => std::fs::write(root.join(path), content).expect("write"),
            None => std::fs::remove_file(root.join(path)).expect("remove"),
        }
        git(root, &["add", "-A"]);
        git(root, &["commit", "-qm", "next"]);
        git(root, &["rev-parse", "HEAD"])
    }

    #[test]
    fn commits__each_kind_of_difference__has_its_answer() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path();
        git(root, &["init", "-q"]);
        let first = commit(root, "a.js", Some("export function a() {}\n"));
        let document = commit(root, "notes.md", Some("text\n"));
        let added = commit(root, "b.js", Some("export function b() {}\n"));
        let deleted = commit(root, "b.js", None);
        let answer = |old: &str, new: &str| compare_commits(root, Some(old), Some(new));

        assert_eq!(answer(&first, &first), GraphCommit::Same);
        assert_eq!(answer(&first, &document), GraphCommit::OnlyOtherFiles);
        assert_eq!(answer(&document, &added), GraphCommit::Differs { files: 1 });
        assert_eq!(answer(&added, &deleted), GraphCommit::Differs { files: 1 });
        assert_eq!(answer(&deleted, &added), GraphCommit::Differs { files: 1 });
        assert_eq!(answer(&"1".repeat(40), &first), GraphCommit::UnknownCommit);
        assert_eq!(
            compare_commits(root, None, Some(&first)),
            GraphCommit::NotRecorded
        );
    }
}
