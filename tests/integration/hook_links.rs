//! Track 0836: the links to tests survive a commit. These tests run real `git`
//! with the hooks that `ledgerful init` installs.

use crate::hook_post_merge::Repo;
use serde_json::Value;

fn tests_of_h(repo: &Repo) -> Vec<String> {
    let output = repo
        .command(env!("CARGO_BIN_EXE_ledgerful"), &repo.root)
        .args(["tests", "-e", "h", "--json"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let json: Value = serde_json::from_slice(&output.stdout).unwrap();
    let mut tests: Vec<String> = json["mappings"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| item["test"].as_str().map(str::to_string))
        .collect();
    tests.sort();
    tests
}

#[test]
#[allow(non_snake_case)]
fn a_commit_through_the_hook_keeps_the_links_to_tests__slow() {
    let repo = Repo::new(&[]);
    repo.write(&repo.root, "src/b.py", "def h(a):\n    return a + 1\n");
    repo.commit(
        "tests/test_b.py",
        "from src.b import h\n\n\ndef test_h():\n    assert h(1) == 2\n",
        "feat: b",
    );
    // A full index records how long the graph and the links take.
    repo.ledgerful(&["index"]);
    let before = tests_of_h(&repo);
    assert!(!before.is_empty());

    repo.commit("src/b.py", "def h(a):\n    return a + 2\n", "fix: b");

    assert_eq!(tests_of_h(&repo), before);
    let storage = repo.storage();
    let missing: bool = storage
        .get_connection()
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM index_metadata WHERE key = 'test_links_missing')",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert!(!missing);
}
