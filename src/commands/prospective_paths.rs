//! `--paths` entries as paths of the repository (0829).

use crate::util::spelling::spelled_on_disk;
use miette::Diagnostic;
use path_clean::PathClean;
use std::path::{Path, PathBuf};
use thiserror::Error;

#[derive(Debug, Error, Diagnostic)]
pub enum ProspectivePathError {
    #[error("--paths entry {path} is outside the repository at {root}")]
    Outside { path: String, root: String },
    #[error("--paths entry {path} is a URL, not a path")]
    Url { path: String },
    #[error("cannot resolve the repository root {root}")]
    Root {
        root: String,
        #[source]
        source: std::io::Error,
    },
}

/// The root with links, short names and letter case resolved, as
/// [`repo_relative`] expects it.
pub(crate) fn resolve_root(root: &Path) -> Result<PathBuf, ProspectivePathError> {
    std::fs::canonicalize(root).map_err(|source| ProspectivePathError::Root {
        root: shown(root),
        source,
    })
}

/// `raw` (absolute, or relative to the root) as a path below `root` with `/`.
/// The file does not need to exist.
pub(crate) fn repo_relative(root: &Path, raw: &str) -> Result<String, ProspectivePathError> {
    let mut given = raw.replace('\\', "/");
    if let Some(rest) = given.strip_prefix("//?/") {
        given = match rest.strip_prefix("UNC/") {
            Some(share) => format!("//{share}"),
            None => rest.to_string(),
        };
    }
    let outside = || ProspectivePathError::Outside {
        path: raw.replace('\\', "/"),
        root: shown(root),
    };
    // `file:///C:/x` would pass for a file still to be written.
    if given.contains("://") {
        return Err(ProspectivePathError::Url { path: given });
    }
    // Elsewhere than on Windows `C:/x` would pass for a relative path.
    let bytes = given.as_bytes();
    if !cfg!(windows) && bytes.len() > 2 && bytes[0].is_ascii_alphabetic() && &bytes[1..3] == b":/"
    {
        return Err(outside());
    }
    let full = root.join(&given).clean();
    let below = below_root(root, &full).ok_or_else(outside)?;
    let below = below.to_string_lossy().replace('\\', "/");
    if below.is_empty() {
        return Ok(".".to_string());
    }
    Ok(spelled_on_disk(root, &below))
}

/// The part of `full` below `root`. A link inside the repository keeps its own
/// path.
fn below_root(root: &Path, full: &Path) -> Option<PathBuf> {
    // The highest folder that is the root, however it is written.
    let mut ancestors: Vec<&Path> = full.ancestors().collect();
    ancestors.reverse();
    let same = ancestors
        .into_iter()
        .find(|above| std::fs::canonicalize(above).is_ok_and(|real| real == root));
    if let Some(above) = same {
        return full.strip_prefix(above).ok().map(Path::to_path_buf);
    }
    // A link from outside to a folder below the root.
    let (above, real) = full
        .ancestors()
        .skip(1)
        .find_map(|above| Some((above, std::fs::canonicalize(above).ok()?)))?;
    let rest = full.strip_prefix(above).ok()?;
    real.join(rest)
        .strip_prefix(root)
        .ok()
        .map(Path::to_path_buf)
}

fn shown(path: &Path) -> String {
    dunce::simplified(path).to_string_lossy().replace('\\', "/")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn repo() -> (tempfile::TempDir, PathBuf) {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path().join("repo");
        fs::create_dir_all(root.join("src")).expect("mkdir");
        fs::write(root.join("src/app.ts"), "x").expect("write");
        (tmp, root)
    }

    fn relative(root: &Path, raw: &str) -> Result<String, ProspectivePathError> {
        repo_relative(&resolve_root(root).expect("root"), raw)
    }

    fn text(path: &Path) -> String {
        path.to_str().expect("utf8").to_string()
    }

    #[test]
    fn absolute_and_relative_give_the_short_path() {
        let (_tmp, root) = repo();
        let full = text(&root.join("src/app.ts"));
        let real = text(
            &resolve_root(&root)
                .expect("root")
                .join("src")
                .join("app.ts"),
        );
        for raw in [
            full.clone(),
            full.replace('\\', "/"),
            // With the `\\?\` prefix on Windows.
            real,
            "src/app.ts".to_string(),
            "src\\app.ts".to_string(),
            "./src/./app.ts".to_string(),
            "src/gone/../app.ts".to_string(),
            "../repo/src/app.ts".to_string(),
        ] {
            assert_eq!(relative(&root, &raw).expect(&raw), "src/app.ts", "{raw}");
        }
    }

    #[test]
    fn a_path_that_is_not_on_disk_is_allowed() {
        let (_tmp, root) = repo();
        for raw in [
            text(&root.join("src/new/deep.ts")),
            "src/new/deep.ts".to_string(),
        ] {
            assert_eq!(relative(&root, &raw).expect(&raw), "src/new/deep.ts");
        }
    }

    #[test]
    fn the_root_itself_is_a_dot() {
        let (_tmp, root) = repo();
        assert_eq!(relative(&root, &text(&root)).expect("root"), ".");
        assert_eq!(relative(&root, "src/..").expect("dots"), ".");
    }

    #[test]
    fn a_path_outside_the_repository_is_an_error() {
        let (tmp, root) = repo();
        for raw in [
            text(&tmp.path().join("other.ts")),
            text(&tmp.path().join("repo-two/src/app.ts")),
            "../other.ts".to_string(),
            "src/../../other.ts".to_string(),
        ] {
            let error = relative(&root, &raw).expect_err(&raw).to_string();
            assert!(error.contains(&raw.replace('\\', "/")), "{error}");
            assert!(error.contains("/repo"), "{error}");
            assert!(!error.contains('\\'), "{error}");
        }
    }

    #[test]
    fn the_name_on_disk_wins_where_letter_case_is_ignored() {
        let (_tmp, root) = repo();
        let ignores_case = root.join("SRC").exists();
        let existing = relative(&root, "SRC/App.ts").expect("existing");
        let new = relative(&root, "SRC/New.ts").expect("new");
        if ignores_case {
            assert_eq!(existing, "src/app.ts");
            assert_eq!(new, "src/New.ts");
        } else {
            assert_eq!(existing, "SRC/App.ts");
            assert_eq!(new, "SRC/New.ts");
        }
    }

    #[test]
    fn a_url_is_an_error() {
        let (_tmp, root) = repo();
        for raw in ["file:///C:/repo/src/app.ts", "file:///repo/src/app.ts"] {
            let error = relative(&root, raw).expect_err(raw).to_string();
            assert!(error.contains("is a URL"), "{error}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn drive_letter_in_either_case() {
        let (_tmp, root) = repo();
        let full = text(&root.join("src/app.ts"));
        for raw in [
            format!("{}{}", full[..1].to_ascii_lowercase(), &full[1..]),
            format!("{}{}", full[..1].to_ascii_uppercase(), &full[1..]),
        ] {
            assert_eq!(relative(&root, &raw).expect(&raw), "src/app.ts", "{raw}");
        }
    }

    #[cfg(not(windows))]
    #[test]
    fn a_drive_path_is_outside_elsewhere() {
        let (_tmp, root) = repo();
        assert!(relative(&root, "C:\\repo\\src\\app.ts").is_err());
    }

    fn link_folder(target: &Path, link: &Path) {
        #[cfg(unix)]
        std::os::unix::fs::symlink(target, link).expect("symlink");
        // A junction needs no special right, unlike a symbolic link.
        #[cfg(windows)]
        assert!(
            std::process::Command::new("cmd")
                .args(["/C", "mklink", "/J"])
                .arg(link)
                .arg(target)
                .output()
                .expect("mklink")
                .status
                .success()
        );
    }

    #[test]
    fn links_to_the_root_and_into_it_are_followed() {
        let (tmp, root) = repo();
        let to_root = tmp.path().join("to-root");
        let to_src = tmp.path().join("to-src");
        link_folder(&root, &to_root);
        link_folder(&root.join("src"), &to_src);
        for raw in [
            text(&to_root.join("src/app.ts")),
            text(&to_src.join("app.ts")),
        ] {
            assert_eq!(relative(&root, &raw).expect(&raw), "src/app.ts", "{raw}");
        }
        // The root given through the link.
        assert_eq!(
            relative(&to_root, &text(&root.join("src/app.ts"))).expect("linked root"),
            "src/app.ts"
        );
    }

    #[test]
    fn a_link_inside_the_repository_keeps_its_path() {
        let (tmp, root) = repo();
        let elsewhere = tmp.path().join("elsewhere");
        fs::create_dir_all(&elsewhere).expect("mkdir");
        link_folder(&elsewhere, &root.join("linked"));
        let raw = text(&root.join("linked"));
        assert_eq!(relative(&root, &raw).expect("folder link"), "linked");

        #[cfg(unix)]
        {
            fs::write(elsewhere.join("out.ts"), "x").expect("write");
            std::os::unix::fs::symlink(elsewhere.join("out.ts"), root.join("src/link.ts"))
                .expect("symlink");
            let raw = text(&root.join("src/link.ts"));
            assert_eq!(relative(&root, &raw).expect("file link"), "src/link.ts");
        }
    }
}
