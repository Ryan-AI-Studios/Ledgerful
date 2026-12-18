//! Which Deno, Python, Go or Node fast planner owns a repository, for result wording
//! only (0698). Nothing here plans a step or changes a refusal.
//!
//! `fast_language` matches every `FastEcosystem` variant by name and has no
//! wildcard arm, so a planner added later does not silently inherit the new
//! `Verification passed: ...` / `No checks ran: ...` wording: adding a variant
//! stops this file compiling until the new variant is placed on purpose.

use super::ecosystem::FastEcosystem;
use super::embedded::RustCrates;
use super::{deno, go, node, python};
use crate::impact::packet::ImpactPacket;
use crate::platform::repository::RepositoryProfile;
use std::path::Path;

/// The fast planner that owns a repository.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FastLanguage {
    Deno,
    Python,
    Go,
    Node,
}

impl FastLanguage {
    /// JSON value of `fastCheck.language`.
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Deno => "deno",
            Self::Python => "python",
            Self::Go => "go",
            Self::Node => "node",
        }
    }

    /// What a project of this kind would have planned beyond whitespace checks.
    pub(crate) fn tests_phrase(self) -> &'static str {
        match self {
            Self::Deno => "Deno tasks",
            Self::Python => "Python tests",
            Self::Go => "Go tests",
            Self::Node => "Node scripts (lint, test:ci or build)",
        }
    }
}

/// The owning language, using the same Rust memo the planner sees
/// (`rust_crates.unwrap_or(RustCrates::Absent)`). Cargo, and a repository with
/// no planner, give `None`.
pub(crate) fn fast_language(
    profile: &RepositoryProfile,
    detected: RustCrates,
    repo_root: &Path,
) -> Option<FastLanguage> {
    match FastEcosystem::for_repository(profile, detected, repo_root) {
        Some(FastEcosystem::Deno) => Some(FastLanguage::Deno),
        Some(FastEcosystem::Python) => Some(FastLanguage::Python),
        Some(FastEcosystem::Go) => Some(FastLanguage::Go),
        Some(FastEcosystem::Node) => Some(FastLanguage::Node),
        Some(FastEcosystem::Cargo) | None => None,
    }
}

/// True when the planner of `language` takes `path` as a cheap document or image.
pub(crate) fn is_document(language: FastLanguage, path: &Path) -> bool {
    match language {
        FastLanguage::Deno => deno::is_cheap_document(path),
        FastLanguage::Python => python::is_cheap_document(path),
        FastLanguage::Go => go::is_cheap_document(path),
        FastLanguage::Node => node::is_cheap_document(path),
    }
}

/// The planner's own "only documents changed" rule (both `path` and `old_path`
/// of every change must be documents).
pub(crate) fn documents_only(language: FastLanguage, packet: &ImpactPacket) -> bool {
    match language {
        FastLanguage::Deno => deno::only_cheap_docs(packet),
        FastLanguage::Python => python::only_cheap_docs(packet),
        FastLanguage::Go => go::only_cheap_docs(packet),
        FastLanguage::Node => node::only_cheap_docs(packet),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::impact::packet::ChangedFile;
    use std::fs;
    use std::path::PathBuf;

    const PYTHON_MARKER: &str = "[project]\nname = \"fx\"\n";
    const GO_MARKER: &str = "module fx\n\ngo 1.22\n";
    const PACKAGE_JSON: &str = "{\"name\":\"fx\",\"version\":\"1.0.0\"}\n";

    fn language_of(files: &[(&str, &str)], detected: RustCrates) -> Option<FastLanguage> {
        let tmp = tempfile::tempdir().expect("tempdir");
        for (relative, body) in files {
            fs::write(tmp.path().join(relative), body).expect("write marker");
        }
        let profile = crate::platform::repository::detect_repository(tmp.path());
        fast_language(&profile, detected, tmp.path())
    }

    #[test]
    fn fast_language_cargo_and_nested_crates_give_none() {
        assert_eq!(
            language_of(
                &[(
                    "Cargo.toml",
                    "[package]\nname = \"fx\"\nversion = \"0.1.0\"\n"
                )],
                RustCrates::Absent
            ),
            None,
            "a Rust root is planned by Cargo"
        );
        assert_eq!(
            language_of(&[("pyproject.toml", PYTHON_MARKER)], RustCrates::Absent),
            Some(FastLanguage::Python),
            "a Python root with no nested crates"
        );
        assert_eq!(
            language_of(&[("pyproject.toml", PYTHON_MARKER)], RustCrates::Present),
            None,
            "a strict nested-crate memo makes Cargo the planner"
        );
        assert_eq!(
            language_of(&[("go.mod", GO_MARKER)], RustCrates::Unknown("unreadable")),
            None,
            "an unknown memo is strict too"
        );
    }

    #[test]
    fn fast_language_names_a_node_project_and_leaves_mixed_and_unmarked_alone() {
        assert_eq!(
            language_of(&[("deno.json", "{}\n")], RustCrates::Absent),
            Some(FastLanguage::Deno)
        );
        assert_eq!(
            language_of(&[("go.mod", GO_MARKER)], RustCrates::Absent),
            Some(FastLanguage::Go)
        );
        assert_eq!(
            language_of(
                &[("deno.json", "{}\n"), ("pyproject.toml", PYTHON_MARKER)],
                RustCrates::Absent
            ),
            Some(FastLanguage::Deno),
            "Deno wins the tie with a Python marker"
        );
        assert_eq!(
            language_of(
                &[("deno.json", "{}\n"), ("go.mod", GO_MARKER)],
                RustCrates::Absent
            ),
            Some(FastLanguage::Deno),
            "Deno wins the tie with go.mod"
        );
        assert_eq!(
            language_of(&[("package.json", PACKAGE_JSON)], RustCrates::Absent),
            Some(FastLanguage::Node),
            "a Node-only root is planned by Node"
        );
        assert_eq!(
            language_of(
                &[
                    ("pyproject.toml", PYTHON_MARKER),
                    ("package.json", PACKAGE_JSON)
                ],
                RustCrates::Absent
            ),
            None,
            "a Python marker beside package.json selects no planner"
        );
        assert_eq!(language_of(&[], RustCrates::Absent), None, "unmarked");
    }

    #[test]
    fn fast_language_names_a_node_only_root_and_its_label_and_phrase() {
        assert_eq!(
            language_of(&[("package.json", PACKAGE_JSON)], RustCrates::Absent),
            Some(FastLanguage::Node)
        );
        assert_eq!(
            language_of(&[("package.json", PACKAGE_JSON)], RustCrates::Present),
            None,
            "a strict nested-crate memo makes Cargo the planner"
        );
        assert_eq!(
            language_of(
                &[("package.json", PACKAGE_JSON)],
                RustCrates::Unknown("unreadable")
            ),
            None,
            "an unknown memo is strict too"
        );
        assert_eq!(
            language_of(
                &[(
                    "Cargo.toml",
                    "[package]\nname = \"fx\"\nversion = \"0.1.0\"\n"
                )],
                RustCrates::Absent
            ),
            None,
            "a Cargo.toml root is planned by Cargo"
        );
        assert_eq!(FastLanguage::Node.label(), "node");
        assert_eq!(
            FastLanguage::Node.tests_phrase(),
            "Node scripts (lint, test:ci or build)"
        );
    }

    #[test]
    fn deno_is_cheap_document_true_for_documents_and_images_only() {
        assert!(deno::is_cheap_document(Path::new("README.md")));
        assert!(deno::is_cheap_document(Path::new("docs/guide.md")));
        assert!(deno::is_cheap_document(Path::new("docs/logo.png")));
        assert!(!deno::is_cheap_document(Path::new("src/app.ts")));
        assert!(!deno::is_cheap_document(Path::new("src/app_test.ts")));
    }

    #[test]
    fn python_is_cheap_document_true_for_documents_and_images_only() {
        assert!(python::is_cheap_document(Path::new("README.md")));
        assert!(python::is_cheap_document(Path::new("docs/guide.md")));
        assert!(python::is_cheap_document(Path::new("docs/logo.png")));
        assert!(!python::is_cheap_document(Path::new("src/pkg/mod.py")));
        assert!(!python::is_cheap_document(Path::new("tests/test_mod.py")));
    }

    #[test]
    fn go_is_cheap_document_true_for_documents_and_images_only() {
        assert!(go::is_cheap_document(Path::new("README.md")));
        assert!(go::is_cheap_document(Path::new("docs/guide.md")));
        assert!(go::is_cheap_document(Path::new("docs/logo.png")));
        assert!(!go::is_cheap_document(Path::new("a/a.go")));
        assert!(!go::is_cheap_document(Path::new("a/a_test.go")));
    }

    #[test]
    fn node_is_cheap_document_and_only_cheap_docs_follow_the_planner_rule() {
        for path in [
            "README.md",
            "CONTRIBUTING.md",
            "NOTICE",
            "docs/guide.md",
            "docs/logo.png",
        ] {
            assert!(node::is_cheap_document(Path::new(path)), "{path}");
        }
        for path in [
            "src/app.js",
            "src/a.mts",
            ".gitignore",
            "docs/notes.txt",
            "package.json",
        ] {
            assert!(!node::is_cheap_document(Path::new(path)), "{path}");
        }
        let packet_of = |paths: &[(&str, Option<&str>)]| ImpactPacket {
            changes: paths
                .iter()
                .map(|(path, old_path)| ChangedFile {
                    path: PathBuf::from(path),
                    status: "Modified".to_string(),
                    old_path: old_path.map(PathBuf::from),
                    ..Default::default()
                })
                .collect(),
            ..Default::default()
        };
        assert!(node::only_cheap_docs(&packet_of(&[
            ("README.md", None),
            ("docs/guide.md", None),
        ])));
        assert!(!node::only_cheap_docs(&packet_of(&[])));
        assert!(!node::only_cheap_docs(&packet_of(&[
            ("README.md", None),
            ("src/app.js", None),
        ])));
        assert!(!node::only_cheap_docs(&packet_of(&[(
            "docs/a.md",
            Some("src/a.js")
        )])));
        assert!(node::only_cheap_docs(&packet_of(&[(
            "docs/b.md",
            Some("docs/a.md")
        )])));
    }
}
