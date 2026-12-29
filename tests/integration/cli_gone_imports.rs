//! 0820: a file that still imports a deleted or moved file makes the change high.
//! 0821: so does one that still imports a name that a changed file no longer has.

use crate::common::{git_add_and_commit, git_cmd, run_cli_isolated, setup_git_repo};
use serde_json::Value;
use std::fs;
use std::path::Path;
use tempfile::{TempDir, tempdir};

const KIND: &str = "Imports a file that is gone: ";
const NAME_KIND: &str = "Imports a name that is gone: ";

fn write(root: &Path, path: &str, content: &str) {
    let path = root.join(path);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, content).unwrap();
}

fn ledgerful(root: &Path, args: &[&str]) -> String {
    let (stdout, stderr, code) = run_cli_isolated(root, args);
    assert_eq!(code, 0, "{args:?}: stdout={stdout} stderr={stderr}");
    stdout
}

fn repo(files: &[(&str, &str)]) -> TempDir {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    setup_git_repo(root);
    write(root, ".git/info/exclude", "home/\n.ledgerful/\n");
    for (path, content) in files {
        write(root, path, content);
    }
    git_add_and_commit(root, "initial");
    ledgerful(root, &["init"]);
    ledgerful(root, &["index"]);
    tmp
}

/// `None` removes the file.
fn edit(root: &Path, edits: &[(&str, Option<&str>)]) {
    for (path, content) in edits {
        match content {
            Some(content) => write(root, path, content),
            None => fs::remove_file(root.join(path)).unwrap(),
        }
    }
}

fn context(root: &Path, extra: &[&str]) -> Value {
    let mut args = vec!["change-context", "--json", "--detail", "standard"];
    args.extend(extra);
    serde_json::from_str(&ledgerful(root, &args)).unwrap()
}

fn gone_reasons(report: &Value) -> Vec<String> {
    reasons_of(report, KIND)
}

fn reasons_of(report: &Value, kind: &str) -> Vec<String> {
    report["riskReasons"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter_map(|reason| reason.strip_prefix(kind))
        .map(str::to_string)
        .collect()
}

struct Case {
    name: &'static str,
    base: &'static [(&'static str, &'static str)],
    edits: &'static [(&'static str, Option<&'static str>)],
    expected: &'static [&'static str],
}

const JS_A: &str = "export function load(x) {\n  return x;\n}\n";
const JS_B: &str = "import { load } from './a';\nexport function run() {\n  return load(1);\n}\n";
const PY_A: &str = "def load(x):\n    return x\n";
const PY_B: &str = "from a import load\n\ndef run():\n    return load(1)\n";

fn run(cases: &[Case]) {
    run_kind(cases, KIND);
}

fn run_kind(cases: &[Case], kind: &str) {
    for case in cases {
        let tmp = repo(case.base);
        let root = tmp.path();
        edit(root, case.edits);
        for staged in [false, true] {
            if staged {
                git_cmd(root, &["add", "-A"]);
            }
            let report = context(root, &[]);
            let name = case.name;
            assert_eq!(
                reasons_of(&report, kind),
                case.expected,
                "{name} staged={staged}: {report:#}"
            );
        }
    }
}

#[test]
#[allow(non_snake_case)]
fn a_broken_import_is_high_in_every_language__slow() {
    run(&[
        Case {
            name: "js moved, importer left",
            base: &[("a.js", JS_A), ("b.js", JS_B)],
            edits: &[("a.js", None), ("lib/a.js", Some(JS_A))],
            expected: &["b.js imports ./a"],
        },
        Case {
            name: "py moved, importer left",
            base: &[("a.py", PY_A), ("b.py", PY_B)],
            edits: &[("a.py", None), ("lib/a.py", Some(PY_A))],
            expected: &["b.py imports a"],
        },
        Case {
            name: "rs moved, mod left",
            base: &[
                ("Cargo.toml", "[package]\nname=\"t\"\nversion=\"0.1.0\"\n"),
                ("src/lib.rs", "pub mod a;\n"),
                ("src/a.rs", "pub fn load() {}\n"),
            ],
            edits: &[("src/a.rs", None), ("src/c.rs", Some("pub fn load() {}\n"))],
            expected: &["src/lib.rs imports mod a"],
        },
        Case {
            name: "side effect import",
            base: &[("a.js", "globalThis.x = 1;\n"), ("b.js", "import './a';\n")],
            edits: &[("a.js", None)],
            expected: &["b.js imports ./a"],
        },
        Case {
            name: "only the declaration is left",
            base: &[
                ("a.mjs", JS_A),
                ("a.d.ts", "export function load(x: number): number;\n"),
                ("b.mjs", "import { load } from './a.mjs';\nload(1);\n"),
                ("c.ts", "import { load } from './a.mjs';\nload(1);\n"),
            ],
            edits: &[("a.mjs", None)],
            expected: &["b.mjs imports ./a.mjs"],
        },
        Case {
            name: "only a constant used",
            base: &[
                ("a.js", "export const LIMIT = 1;\n"),
                (
                    "b.js",
                    "import { LIMIT } from './a';\nexport const b = LIMIT;\n",
                ),
            ],
            edits: &[("a.js", None)],
            expected: &["b.js imports ./a"],
        },
        Case {
            name: "py constant",
            base: &[("a.py", "LIMIT = 1\n"), ("b.py", "from a import LIMIT\n")],
            edits: &[("a.py", None)],
            expected: &["b.py imports a"],
        },
        Case {
            name: "py module of a package",
            base: &[
                ("pkg/__init__.py", ""),
                ("pkg/a.py", PY_A),
                ("pkg/b.py", "from . import a\n"),
            ],
            edits: &[("pkg/a.py", None)],
            expected: &["pkg/b.py imports .a"],
        },
        Case {
            name: "py module of a package that a manifest names",
            base: &[
                ("pyproject.toml", "[project]\nname = \"shop\"\n"),
                ("shop/__init__.py", ""),
                ("shop/a.py", PY_A),
                ("run.py", "from shop.a import load\nload(1)\n"),
            ],
            edits: &[("shop/a.py", None)],
            expected: &["run.py imports shop.a"],
        },
        Case {
            name: "py module below src",
            base: &[
                ("pyproject.toml", "[project]\nname = \"shop\"\n"),
                ("src/shop/__init__.py", ""),
                ("src/shop/a.py", PY_A),
                ("tests/test_a.py", "from shop.a import load\nload(1)\n"),
            ],
            edits: &[("src/shop/a.py", None)],
            expected: &["tests/test_a.py imports shop.a"],
        },
        Case {
            name: "export from and require",
            base: &[
                ("a.ts", "export const a = 1;\n"),
                ("b.ts", "export * from './a';\n"),
                ("c.js", "const a = require('./a');\n"),
            ],
            edits: &[("a.ts", None)],
            expected: &["b.ts imports ./a", "c.js imports ./a"],
        },
    ]);
}

#[test]
#[allow(non_snake_case)]
fn an_import_that_still_leads_somewhere_says_nothing__slow() {
    const LIB_B: &str = "import { load } from './lib/a';\nexport const b = load;\n";
    run(&[
        Case {
            name: "importer updated",
            base: &[("a.js", JS_A), ("b.js", JS_B)],
            edits: &[
                ("a.js", None),
                ("lib/a.js", Some(JS_A)),
                ("b.js", Some(LIB_B)),
            ],
            expected: &[],
        },
        Case {
            name: "importer deleted",
            base: &[("a.js", JS_A), ("b.js", JS_B)],
            edits: &[("a.js", None), ("b.js", None)],
            expected: &[],
        },
        Case {
            name: "a.js became a.ts",
            base: &[("a.js", JS_A), ("b.js", JS_B)],
            edits: &[("a.js", None), ("a.ts", Some(JS_A))],
            expected: &[],
        },
        Case {
            name: "a.js became a folder",
            base: &[("a.js", JS_A), ("b.js", JS_B)],
            edits: &[("a.js", None), ("a/index.js", Some(JS_A))],
            expected: &[],
        },
        Case {
            name: "a folder with index.json",
            base: &[
                ("a/index.js", "module.exports = {};\n"),
                ("a/index.json", "{}\n"),
                ("b.js", "const a = require('./a');\n"),
            ],
            edits: &[("a/index.js", None)],
            expected: &[],
        },
        Case {
            name: "module in a source folder",
            base: &[("a.py", PY_A), ("b.py", PY_B)],
            edits: &[("a.py", None), ("src/a.py", Some(PY_A))],
            expected: &[],
        },
        Case {
            name: "alias and package",
            base: &[
                ("a.js", JS_A),
                ("b.js", "import x from '@/a';\nimport y from 'a';\n"),
            ],
            edits: &[("a.js", None)],
            expected: &[],
        },
        Case {
            name: "made by a build now",
            base: &[
                ("gen/a.js", JS_A),
                ("b.js", "import { load } from './gen/a';\nload(1);\n"),
            ],
            edits: &[("gen/a.js", None), (".gitignore", Some("gen/\n"))],
            expected: &[],
        },
        Case {
            name: "a package from outside took over",
            base: &[
                ("yaml.py", PY_A),
                ("b.py", "import yaml\n"),
                ("requirements.txt", "yaml==6.0\n"),
            ],
            edits: &[("yaml.py", None)],
            expected: &[],
        },
        Case {
            name: "a package of another name took over",
            base: &[
                ("yaml/__init__.py", ""),
                ("yaml/loader.py", PY_A),
                ("b.py", "import yaml.loader\n"),
                ("requirements.txt", "PyYAML==6.0\n"),
            ],
            edits: &[("yaml/__init__.py", None), ("yaml/loader.py", None)],
            expected: &[],
        },
        Case {
            name: "a package was added with the change",
            base: &[
                ("PIL/__init__.py", PY_A),
                ("b.py", "from PIL import load\n"),
                ("requirements.txt", "flask==3.0\n"),
            ],
            edits: &[
                ("PIL/__init__.py", None),
                ("requirements.txt", Some("flask==3.0\npillow==11.0\n")),
            ],
            expected: &[],
        },
        Case {
            name: "the package has the name itself",
            base: &[
                ("pkg/__init__.py", "a = 1\n"),
                ("pkg/a.py", PY_A),
                ("b.py", "from pkg import a\n"),
            ],
            edits: &[("pkg/a.py", None)],
            expected: &[],
        },
        Case {
            name: "a folder imports without its __init__",
            base: &[
                ("data/__init__.py", ""),
                ("data/py.typed", "x\n"),
                ("b.py", "import data\n"),
            ],
            edits: &[("data/__init__.py", None)],
            expected: &[],
        },
        Case {
            name: "a folder below src imports without its __init__",
            base: &[
                ("src/shop/__init__.py", ""),
                ("src/shop/a.py", PY_A),
                ("tests/test_a.py", "import shop\nfrom shop import a\n"),
            ],
            edits: &[("src/shop/__init__.py", None)],
            expected: &[],
        },
        Case {
            name: "standard library",
            base: &[
                ("pkg/__init__.py", ""),
                ("pkg/logging.py", PY_A),
                ("pkg/b.py", "import logging\n"),
            ],
            edits: &[("pkg/logging.py", None)],
            expected: &[],
        },
        Case {
            name: "nobody imports",
            base: &[("a.js", JS_A), ("b.js", "export const z = 1;\n// './a'\n")],
            edits: &[("a.js", None), ("lib/a.js", Some(JS_A))],
            expected: &[],
        },
    ]);
}

#[test]
#[allow(non_snake_case)]
fn level_first_line_and_read_set__slow() {
    let tmp = repo(&[("a.js", JS_A), ("b.js", JS_B)]);
    let root = tmp.path();
    edit(root, &[("a.js", None), ("lib/a.js", Some(JS_A))]);
    let report = context(root, &[]);
    assert_eq!(report["riskLevel"], "high", "{report:#}");
    let line = report["agentSummary"]["riskOneLiner"].as_str().unwrap();
    assert!(
        line.starts_with("high: b.js still imports ./a, which is gone"),
        "{line}"
    );
    assert!(
        report["readSet"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["path"] == "b.js"),
        "{report:#}"
    );
    // A planned path has no edit.
    assert!(gone_reasons(&context(root, &["--paths", "a.js"])).is_empty());

    // Kept in the index only: the file is still there.
    let tmp = repo(&[("a.js", JS_A), ("b.js", JS_B)]);
    git_cmd(tmp.path(), &["rm", "-q", "--cached", "a.js"]);
    assert!(gone_reasons(&context(tmp.path(), &[])).is_empty());
}

#[test]
#[allow(non_snake_case)]
fn an_import_that_may_fail_is_medium__slow() {
    let tmp = repo(&[
        ("a.py", PY_A),
        (
            "b.py",
            "try:\n    import a\nexcept ImportError:\n    a = None\n",
        ),
    ]);
    edit(tmp.path(), &[("a.py", None)]);
    let report = context(tmp.path(), &[]);
    assert_eq!(gone_reasons(&report), ["b.py imports a"], "{report:#}");
    assert_eq!(report["riskLevel"], "medium", "{report:#}");
}

#[test]
#[allow(non_snake_case)]
fn a_range_is_read_at_its_head__slow() {
    let tmp = repo(&[("a.js", JS_A), ("b.js", JS_B)]);
    let root = tmp.path();
    edit(root, &[("a.js", None)]);
    git_add_and_commit(root, "delete a");
    // Not part of the compared head.
    write(root, "b.js", "export const b = 1;\n");
    let report = context(root, &["--base-ref", "HEAD~1"]);
    assert_eq!(gone_reasons(&report), ["b.js imports ./a"], "{report:#}");
}

#[test]
#[allow(non_snake_case)]
fn a_short_report_says_how_many_there_are__slow() {
    let names: Vec<String> = (0..7).map(|i| format!("b{i}.js")).collect();
    let mut files = vec![("a.js", JS_A)];
    files.extend(names.iter().map(|name| (name.as_str(), JS_B)));
    let tmp = repo(&files);
    edit(tmp.path(), &[("a.js", None)]);
    let args = ["change-context", "--json", "--detail", "minimal"];
    let report: Value = serde_json::from_str(&ledgerful(tmp.path(), &args)).unwrap();
    let reasons = gone_reasons(&report);
    assert!(!reasons.is_empty(), "{report:#}");
    assert!(
        reasons.iter().all(|reason| reason.ends_with(" (one of 7)")),
        "{report:#}"
    );
}

const NAMES_A: &str = "export const LIMIT = 1;\nexport const B = 2;\n";
const NAMES_B: &str = "import { LIMIT } from './a';\nexport const b = LIMIT;\n";

#[test]
#[allow(non_snake_case)]
fn a_name_that_is_gone_is_high__slow() {
    run_kind(
        &[
            Case {
                name: "js constant removed",
                base: &[("a.js", NAMES_A), ("b.js", NAMES_B)],
                edits: &[("a.js", Some("export const B = 2;\n"))],
                expected: &["b.js imports LIMIT from ./a"],
            },
            Case {
                name: "no longer exported",
                base: &[("a.js", NAMES_A), ("b.js", NAMES_B)],
                edits: &[("a.js", Some("const LIMIT = 1;\nexport const B = LIMIT;\n"))],
                expected: &["b.js imports LIMIT from ./a"],
            },
            Case {
                name: "default, type and re-export",
                base: &[
                    (
                        "a.ts",
                        "export default class A {}\nexport interface T {}\nexport const x = 1;\n",
                    ),
                    (
                        "b.ts",
                        "import A from './a';\nimport type { T } from './a';\n",
                    ),
                    ("index.ts", "export { x as y } from './a';\n"),
                ],
                edits: &[("a.ts", Some("export const z = 1;\n"))],
                expected: &[
                    "b.ts imports T from ./a",
                    "b.ts imports default from ./a",
                    "index.ts imports x from ./a",
                ],
            },
            Case {
                name: "require of CommonJS",
                base: &[
                    ("a.js", "exports.load = 1;\nexports.save = 2;\n"),
                    ("b.js", "const { load, save: keep } = require('./a');\n"),
                ],
                edits: &[("a.js", Some("exports.load = 1;\n"))],
                expected: &["b.js imports save from ./a"],
            },
            Case {
                name: "py function renamed",
                base: &[("a.py", PY_A), ("b.py", PY_B)],
                edits: &[("a.py", Some("def read(x):\n    return x\n"))],
                expected: &["b.py imports load from a"],
            },
            Case {
                name: "py name of a project that its manifest names",
                base: &[
                    ("pyproject.toml", "[project]\nname = \"shop\"\n"),
                    ("src/shop/__init__.py", "LIMIT = 1\nRATE = 2\n"),
                    ("tests/test_a.py", "from shop import LIMIT\nprint(LIMIT)\n"),
                ],
                edits: &[("src/shop/__init__.py", Some("RATE = 2\n"))],
                expected: &["tests/test_a.py imports LIMIT from shop"],
            },
            Case {
                name: "py relative import from the package",
                base: &[
                    ("pkg/__init__.py", "LIMIT = 1\n"),
                    ("pkg/b.py", "from . import LIMIT\n"),
                ],
                edits: &[("pkg/__init__.py", Some("OTHER = 1\n"))],
                expected: &["pkg/b.py imports LIMIT from ."],
            },
            Case {
                name: "importer in the change",
                base: &[("a.js", NAMES_A), ("b.js", NAMES_B)],
                edits: &[
                    ("a.js", Some("export const B = 2;\n")),
                    ("b.js", Some("import { LIMIT } from './a';\n")),
                ],
                expected: &["b.js imports LIMIT from ./a"],
            },
        ],
        NAME_KIND,
    );
}

/// 0826: a bare `&` in JSX text is an error for the grammar, and the names of
/// the file went unread.
#[test]
#[allow(non_snake_case)]
fn a_name_removed_beside_a_bare_ampersand_is_reported__slow() {
    run_kind(
        &[Case {
            name: "tsx with bare & in text",
            base: &[
                (
                    "page.tsx",
                    "export const TITLE = 'x';\nexport function Page() {\n  return <h2>Privacy & Telemetry</h2>;\n}\n",
                ),
                ("b.tsx", "import { TITLE } from './page';\nTITLE;\n"),
            ],
            edits: &[(
                "page.tsx",
                Some("export function Page() {\n  return <h2>Privacy & Telemetry</h2>;\n}\n"),
            )],
            expected: &["b.tsx imports TITLE from ./page"],
        }],
        NAME_KIND,
    );
}

#[test]
#[allow(non_snake_case)]
fn a_name_that_may_still_be_there_says_nothing__slow() {
    run_kind(
        &[
            Case {
                name: "importer updated",
                base: &[("a.js", NAMES_A), ("b.js", NAMES_B)],
                edits: &[
                    ("a.js", Some("export const B = 2;\n")),
                    ("b.js", Some("import { B } from './a';\n")),
                ],
                expected: &[],
            },
            Case {
                name: "export star",
                base: &[("a.js", NAMES_A), ("b.js", NAMES_B), ("c.js", NAMES_A)],
                edits: &[("a.js", Some("export * from './c';\n"))],
                expected: &[],
            },
            Case {
                name: "syntax error",
                base: &[("a.js", NAMES_A), ("b.js", NAMES_B)],
                edits: &[("a.js", Some("export const B = (;\n"))],
                expected: &[],
            },
            Case {
                name: "another file answers too",
                base: &[("a.js", NAMES_A), ("a.ts", NAMES_A), ("b.js", NAMES_B)],
                edits: &[("a.js", Some("export const B = 2;\n"))],
                expected: &[],
            },
            Case {
                name: "nobody takes the name",
                base: &[("a.js", NAMES_A), ("b.js", "import { B } from './a';\n")],
                edits: &[("a.js", Some("export const B = 2;\n"))],
                expected: &[],
            },
            Case {
                name: "a submodule has the name",
                base: &[
                    ("pkg/__init__.py", "from .other import a\n"),
                    ("pkg/other.py", "a = 1\n"),
                    ("pkg/a.py", ""),
                    ("b.py", "from pkg import a\n"),
                ],
                edits: &[("pkg/__init__.py", Some(""))],
                expected: &[],
            },
            Case {
                name: "defined under a condition",
                base: &[("a.py", PY_A), ("b.py", PY_B)],
                edits: &[(
                    "a.py",
                    Some("try:\n    from fast import load\nexcept ImportError:\n    load = None\n"),
                )],
                expected: &[],
            },
        ],
        NAME_KIND,
    );
}

#[test]
#[allow(non_snake_case)]
fn a_gone_name_leads_the_first_line__slow() {
    let tmp = repo(&[("a.js", NAMES_A), ("b.js", NAMES_B)]);
    let root = tmp.path();
    edit(root, &[("a.js", Some("export const B = 2;\n"))]);
    let report = context(root, &[]);
    assert_eq!(report["riskLevel"], "high", "{report:#}");
    let line = report["agentSummary"]["riskOneLiner"].as_str().unwrap();
    assert!(
        line.starts_with("high: b.js still imports LIMIT from ./a, which no longer has it"),
        "{line}"
    );
    assert!(
        report["readSet"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["path"] == "b.js"),
        "{report:#}"
    );

    git_add_and_commit(root, "drop LIMIT");
    let report = context(root, &["--base-ref", "HEAD~1"]);
    assert_eq!(
        reasons_of(&report, NAME_KIND),
        ["b.js imports LIMIT from ./a"],
        "{report:#}"
    );
}

#[test]
#[allow(non_snake_case)]
fn a_guarded_import_of_a_gone_name_is_medium__slow() {
    let tmp = repo(&[
        ("a.py", PY_A),
        (
            "b.py",
            "try:\n    from a import load\nexcept ImportError:\n    load = None\n",
        ),
    ]);
    edit(tmp.path(), &[("a.py", Some("X = 1\n"))]);
    git_cmd(tmp.path(), &["add", "-A"]);
    let report = context(tmp.path(), &[]);
    assert_eq!(
        reasons_of(&report, NAME_KIND),
        ["b.py imports load from a"],
        "{report:#}"
    );
    assert_eq!(report["riskLevel"], "medium", "{report:#}");
}

const PATHS: &str = "{\n  // as Next.js writes it\n  \"compilerOptions\": {\n    \"paths\": { \"@/*\": [\"./src/*\"] },\n  },\n}\n";
const ALIAS_B: &str = "import { LIMIT } from '@/lib/a';\nexport const b = LIMIT;\n";
const RELATIVE_C: &str = "import { LIMIT } from './lib/a';\nexport const c = LIMIT;\n";

/// 0825: an alias of `paths` counts as the file that it stands for.
#[test]
#[allow(non_snake_case)]
fn an_import_through_an_alias_is_read__slow() {
    const BASE: &[(&str, &str)] = &[
        ("tsconfig.json", PATHS),
        ("src/lib/a.ts", NAMES_A),
        ("src/b.ts", ALIAS_B),
        ("src/c.ts", RELATIVE_C),
    ];
    const LESS: (&str, Option<&str>) = ("src/lib/a.ts", Some("export const B = 2;\n"));
    const TOUCHED: (&str, Option<&str>) = (
        "tsconfig.json",
        Some("{\"compilerOptions\":{\"strict\":true}}\n"),
    );
    run_kind(
        &[
            Case {
                name: "constant removed",
                base: BASE,
                edits: &[LESS],
                expected: &[
                    "src/b.ts imports LIMIT from @/lib/a",
                    "src/c.ts imports LIMIT from ./lib/a",
                ],
            },
            Case {
                name: "the configuration is part of the change",
                base: BASE,
                edits: &[LESS, TOUCHED],
                expected: &["src/c.ts imports LIMIT from ./lib/a"],
            },
        ],
        NAME_KIND,
    );
    run(&[
        Case {
            name: "file deleted",
            base: BASE,
            edits: &[("src/lib/a.ts", None)],
            expected: &["src/b.ts imports @/lib/a", "src/c.ts imports ./lib/a"],
        },
        Case {
            name: "an alias without the name of the file",
            base: &[
                (
                    "tsconfig.json",
                    "{\"compilerOptions\":{\"paths\":{\"@env\":[\"./src/settings.ts\"]}}}\n",
                ),
                ("src/settings.ts", NAMES_A),
                ("src/b.ts", "import { LIMIT } from '@env';\n"),
            ],
            edits: &[("src/settings.ts", None)],
            expected: &["src/b.ts imports @env"],
        },
    ]);

    let tmp = repo(BASE);
    edit(tmp.path(), &[LESS]);
    git_add_and_commit(tmp.path(), "drop LIMIT");
    let report = context(tmp.path(), &["--base-ref", "HEAD~1"]);
    assert_eq!(report["riskLevel"], "high", "{report:#}");
    assert_eq!(
        reasons_of(&report, NAME_KIND),
        [
            "src/b.ts imports LIMIT from @/lib/a",
            "src/c.ts imports LIMIT from ./lib/a"
        ],
        "{report:#}"
    );
}
