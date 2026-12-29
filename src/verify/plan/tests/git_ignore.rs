use super::*;

/// 0840: a changed `.gitignore` is a document to the Go, Python, Deno and Node
/// planners, in any directory, as README.md is at the root.
#[test]
fn git_ignore_is_a_document_for_every_fast_planner() {
    let files = [".gitignore", "sub/dir/.gitignore", "README.md"];
    let fixtures = [
        ("go", "a/a.go", "a/a_test.go"),
        ("python", "src/pkg/mod.py", "src/pkg/test_mod.py"),
        ("deno", "src/a.ts", "src/a_test.ts"),
        ("node", "src/a.js", "src/a.test.js"),
    ];
    for (language, source, test) in fixtures {
        let all: Vec<&str> = files.iter().copied().chain([source, test]).collect();
        let (_tmp, root) = match language {
            "go" => go_fixture(&all),
            "python" => python_fixture(&all),
            "deno" => deno_fixture(&all),
            _ => node_fixture(&all),
        };
        let plan = |changes: Vec<ChangedFile>| {
            if language == "node" {
                node_plan(&root, changes)
            } else {
                let profile = if language == "deno" {
                    deno_profile(&[], false)
                } else {
                    crate::platform::repository::RepositoryProfile::default()
                };
                deno_plan(&root, changes, &profile, false)
            }
        };
        let modified = |path: &str| py_change(path, "Modified", None);
        let beside = plan(vec![modified(source)]);
        assert!(!beside.refused, "{language}: {beside:?}");
        assert!(!beside.steps.is_empty(), "{language}: {beside:?}");
        let readme = plan(vec![modified("README.md")]);
        assert!(!readme.refused, "{language}: {readme:?}");
        assert!(readme.steps.is_empty(), "{language}: {readme:?}");

        let packaged = plan(vec![modified(source), modified("packaging/.gitignore")]);
        assert!(packaged.refused, "{language}: {packaged:?}");

        for ignore in [".gitignore", "sub/dir/.gitignore"] {
            for status in ["Modified", "Added", "Deleted"] {
                let change = || py_change(ignore, status, None);
                let label = format!("{language}: {status} {ignore}");
                assert_eq!(plan(vec![change()]), readme, "{label} alone");
                assert_eq!(
                    plan(vec![modified(source), change()]),
                    beside,
                    "{label} beside a source"
                );
            }
            assert_eq!(
                plan(vec![py_change(ignore, "Renamed", Some(source))]),
                plan(vec![py_change("README.md", "Renamed", Some(source))]),
                "{language}: source renamed to {ignore}"
            );
            assert_eq!(
                plan(vec![py_change(source, "Renamed", Some(ignore))]),
                plan(vec![py_change(source, "Renamed", Some("README.md"))]),
                "{language}: {ignore} renamed to a source"
            );
            assert_eq!(
                plan(vec![py_change(ignore, "Renamed", Some("README.md"))]),
                readme,
                "{language}: README.md renamed to {ignore}"
            );
        }
    }
}
