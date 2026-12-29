//! 0831: a new environment variable is named the same uncommitted, committed
//! with an old index and committed with a new one.

use crate::common::{
    git_add_and_commit, git_add_and_commit_if_dirty, git_cmd, nested_repo_root, run_cli_isolated,
    setup_git_repo,
};
use serde_json::Value;
use std::fs;
use std::path::Path;
use tempfile::tempdir;

#[derive(Clone, Copy)]
struct Language {
    extension: &'static str,
    /// Stands in front of the reads of `src/a` and of a new file.
    header: &'static str,
    /// Stands in front of the reads of `src/o`.
    imports: &'static str,
    /// One line with `{n}` for its number and `{v}` for the variable.
    read: &'static str,
    /// The same line, edited, with the same variable.
    edited: &'static str,
}

const TYPESCRIPT: Language = Language {
    extension: "ts",
    header: "export function f(a: number) {\n  return a + 1;\n}\n",
    imports: "",
    read: "export const v{n} = process.env.{v};\n",
    edited: "export const v{n} = process.env.{v} ?? \"x\";\n",
};

const PYTHON: Language = Language {
    extension: "py",
    header: "import os\n",
    imports: "import os\n",
    read: "v{n} = os.environ[\"{v}\"]\n",
    edited: "w{n} = os.environ[\"{v}\"]\n",
};

const RUST: Language = Language {
    extension: "rs",
    header: "pub fn add(a: i32) -> i32 {\n    a + 1\n}\n",
    imports: "",
    read: "pub fn v{n}() {\n    let _ = std::env::var(\"{v}\");\n}\n",
    edited: "pub fn v{n}() {\n    let _ = std::env::var(\"{v}\").ok();\n}\n",
};

impl Language {
    fn path(&self, stem: &str) -> String {
        format!("src/{stem}.{}", self.extension)
    }

    fn line(template: &str, number: usize, name: &str) -> String {
        template
            .replace("{n}", &number.to_string())
            .replace("{v}", name)
    }

    fn reads(&self, front: &str, names: &[&str]) -> String {
        let lines: String = names
            .iter()
            .enumerate()
            .map(|(number, name)| Self::line(self.read, number, name))
            .collect();
        format!("{front}{lines}")
    }
}

struct Case {
    name: &'static str,
    /// Path and text; an empty text deletes the file.
    files: Vec<(String, String)>,
    /// Sorted.
    reasons: Vec<String>,
}

fn cases(language: Language) -> Vec<Case> {
    let new = |name: &str| format!("New environment variable dependency: {name}");
    let kept = "Undeclared environment variable in a changed file: MADE_UP_OLD".to_string();
    let count = |from: usize, to: usize, names: &str| {
        format!(
            "New environment variable references in {} ({from} -> {to}), declared: {names}",
            language.path("a")
        )
    };
    let a = |names: &[&str]| (language.path("a"), language.reads(language.header, names));
    let o = |names: &[&str]| (language.path("o"), language.reads(language.imports, names));
    let case = |name, files, reasons| Case {
        name,
        files,
        reasons,
    };
    let old_line = Language::line(language.read, 0, "MADE_UP_OLD");
    let edited_line = Language::line(language.edited, 0, "MADE_UP_OLD");
    let (o_path, o_text) = o(&["MADE_UP_OLD", "MADE_UP_KNOWN"]);
    vec![
        case(
            "one new name",
            vec![a(&["MADE_UP_NEW"])],
            vec![new("MADE_UP_NEW")],
        ),
        case(
            "two new names",
            vec![a(&["MADE_UP_NEW", "MADE_UP_TWO"])],
            vec![new("MADE_UP_NEW"), new("MADE_UP_TWO")],
        ),
        case(
            "a declared name",
            vec![a(&["MADE_UP_KNOWN"])],
            vec![count(0, 1, "MADE_UP_KNOWN")],
        ),
        case(
            "name and declaration together",
            vec![
                a(&["MADE_UP_NEW"]),
                (
                    ".env.example".to_string(),
                    "MADE_UP_KNOWN=1\nMADE_UP_NEW=1\n".to_string(),
                ),
            ],
            vec![count(0, 1, "MADE_UP_NEW")],
        ),
        case(
            "name swapped",
            vec![o(&["MADE_UP_OTHER", "MADE_UP_KNOWN"])],
            vec![format!(
                "Environment variable identities changed in {} (added: [\"MADE_UP_OTHER\"], removed: [\"MADE_UP_OLD\"])",
                language.path("o")
            )],
        ),
        case(
            "line of an old name edited",
            vec![(o_path, o_text.replace(&old_line, &edited_line))],
            vec![kept.clone()],
        ),
        case(
            "old name read once more",
            vec![o(&["MADE_UP_OLD", "MADE_UP_KNOWN", "MADE_UP_OLD"])],
            vec![kept],
        ),
        case("name removed", vec![o(&["MADE_UP_KNOWN"])], vec![]),
        case(
            "a declared name while others go",
            vec![
                o(&["MADE_UP_NEW"]),
                (
                    ".env.example".to_string(),
                    "MADE_UP_KNOWN=1\nMADE_UP_NEW=1\n".to_string(),
                ),
            ],
            vec![format!(
                "New environment variable references in {} (2 -> 1), declared: MADE_UP_NEW",
                language.path("o")
            )],
        ),
        case(
            "one new name in two files",
            vec![
                a(&["MADE_UP_NEW"]),
                o(&["MADE_UP_OLD", "MADE_UP_KNOWN", "MADE_UP_NEW"]),
            ],
            vec![
                format!("{} in {}", new("MADE_UP_NEW"), language.path("a")),
                format!("{} in {}", new("MADE_UP_NEW"), language.path("o")),
            ],
        ),
        case(
            "file deleted",
            vec![(language.path("o"), String::new())],
            vec![],
        ),
        case(
            "new file",
            vec![(
                language.path("new"),
                language.reads(language.header, &["MADE_UP_NEW"]),
            )],
            vec![new("MADE_UP_NEW")],
        ),
    ]
}

fn ledgerful(root: &Path, args: &[&str]) -> String {
    let (stdout, stderr, code) = run_cli_isolated(root, args);
    assert_eq!(code, 0, "{args:?}: stdout={stdout} stderr={stderr}");
    stdout
}

fn check(root: &Path, case: &Case, state: &str, base: &[&str]) {
    let mut args = vec![
        "change-context",
        "--json",
        "--detail",
        "standard",
        "--timeout",
        "0",
    ];
    args.extend_from_slice(base);
    let stdout = ledgerful(root, &args);
    let context: Value = serde_json::from_str(stdout.trim()).unwrap();
    let mut reasons: Vec<&str> = context["riskReasons"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter(|reason| reason.contains("nvironment"))
        .collect();
    reasons.sort_unstable();
    assert_eq!(reasons, case.reasons, "{}, {state}: {context}", case.name);
    if !case.reasons.is_empty() {
        assert_eq!(
            context["riskLevel"], "medium",
            "{}, {state}: {context}",
            case.name
        );
    }
}

fn write(root: &Path, case: &Case) {
    for (path, text) in &case.files {
        if text.is_empty() {
            fs::remove_file(root.join(path)).unwrap();
        } else {
            fs::write(root.join(path), text).unwrap();
        }
    }
}

fn restore(root: &Path) {
    git_cmd(root, &["reset", "-q", "--hard", "HEAD"]);
    git_cmd(root, &["clean", "-fdq", "src"]);
}

fn same_reasons_in_every_state(language: Language) {
    let tmp = tempdir().unwrap();
    let root = nested_repo_root(tmp.path());
    let root = root.as_path();
    setup_git_repo(root);
    git_cmd(root, &["config", "core.autocrlf", "false"]);
    // The synthetic home of the child processes lives inside the repository.
    fs::write(root.join(".git/info/exclude"), "home/\n").unwrap();
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(root.join(language.path("a")), language.header).unwrap();
    fs::write(
        root.join(language.path("o")),
        language.reads(language.imports, &["MADE_UP_OLD", "MADE_UP_KNOWN"]),
    )
    .unwrap();
    fs::write(root.join(".env.example"), "MADE_UP_KNOWN=1\n").unwrap();
    git_add_and_commit(root, "first");
    ledgerful(root, &["init"]);
    // A hook would bring the index up to date behind the test.
    for hook in ["post-commit", "pre-commit", "commit-msg"] {
        let _ = fs::remove_file(root.join(".git/hooks").join(hook));
    }
    git_add_and_commit_if_dirty(root, "init");

    let cases = cases(language);
    for case in &cases {
        write(root, case);
        check(root, case, "uncommitted, empty index", &[]);
        restore(root);
    }
    ledgerful(root, &["index", "--analyze-graph"]);
    for case in &cases {
        write(root, case);
        check(root, case, "uncommitted", &[]);
        git_add_and_commit(root, case.name);
        check(root, case, "old index", &["--base-ref", "HEAD~1"]);
        ledgerful(root, &["index", "--analyze-graph"]);
        check(root, case, "new index", &["--base-ref", "HEAD~1"]);
        git_cmd(root, &["reset", "-q", "--hard", "HEAD~1"]);
        ledgerful(root, &["index", "--analyze-graph"]);
    }
}

#[test]
#[allow(non_snake_case)]
fn typescript_env_reasons_do_not_depend_on_the_index__slow() {
    same_reasons_in_every_state(TYPESCRIPT);
}

#[test]
#[allow(non_snake_case)]
fn python_env_reasons_do_not_depend_on_the_index__slow() {
    same_reasons_in_every_state(PYTHON);
}

#[test]
#[allow(non_snake_case)]
fn rust_env_reasons_do_not_depend_on_the_index__slow() {
    same_reasons_in_every_state(RUST);
}
