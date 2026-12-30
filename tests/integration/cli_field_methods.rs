//! 0847: a method called on a field, such as `self.db.run()` or
//! `this.repo.run()`, or on a typed parameter goes to the method of the class
//! that the field or the parameter has.

use crate::common::{git_add_and_commit, nested_repo_root, run_cli_isolated, setup_git_repo};
use std::fs;
use std::path::{Path, PathBuf};
use tempfile::{TempDir, tempdir};

const KIT_PY: &str = "class Kit:\n    def run(self):\n        pass\n";

/// Another `run`, so that the name alone says nothing.
const OTHER_PY: &str = "class Other:\n    def run(self):\n        pass\n";

const IFACE_PY: &str = r#"from typing import Protocol


class Runner(Protocol):
    def run(self):
        ...
"#;

const APP_PY: &str = r#"from dataclasses import dataclass
from typing import Optional
from kit import Kit
from kit import Kit as Renamed
from iface import Runner
from outside import External


def make():
    pass


class Built:
    def __init__(self):
        self.db = Kit()

    def go(self):
        self.db.run()


class Typed:
    def __init__(self):
        self.db: Renamed = make()

    def go(self):
        self.db.run()


class Declared:
    db: Kit

    def go(self):
        self.db.run()


@dataclass
class Data:
    db: "Kit | None" = None

    def go(self):
        self.db.run()


class Given:
    def __init__(self, db: Optional[Kit] = None):
        self.db = None
        self.db = db

    def go(self):
        self.db.run()


class Base:
    def __init__(self):
        self.db = Kit()


class Below(Base):
    def go(self):
        self.db.run()


def typed(kit: Kit):
    kit.run()


def defaulted(kit: None | Kit = None):
    kit.run()


def variable():
    kit: Kit = make()
    kit.run()


def protocol(runner: Runner):
    runner.run()


class Rebound:
    def __init__(self):
        self.db = Kit()

    def reset(self, value):
        self.db = value

    def go(self):
        self.db.run()


class Outsider:
    db: External

    def go(self):
        self.db.run()


class Static:
    db: Kit

    @staticmethod
    def go(self):
        self.db.run()


class Deep:
    def __init__(self):
        self.a = Kit()

    def go(self):
        self.a.db.run()


def listed(kit: list[Kit]):
    kit.run()


def either(kit: Kit | str):
    kit.run()


def again(kit: Kit):
    kit = make()
    kit.run()


def default_value(kit: Kit, other=kit.run()):
    pass
"#;

const PY_LINKS: [&str; 10] = [
    "app.py:Below.go -> kit.py:Kit.run",
    "app.py:Built.go -> kit.py:Kit.run",
    "app.py:Data.go -> kit.py:Kit.run",
    "app.py:Declared.go -> kit.py:Kit.run",
    "app.py:Given.go -> kit.py:Kit.run",
    "app.py:Typed.go -> kit.py:Kit.run",
    "app.py:defaulted -> kit.py:Kit.run",
    "app.py:protocol -> iface.py:Runner.run",
    "app.py:typed -> kit.py:Kit.run",
    "app.py:variable -> kit.py:Kit.run",
];

const KIT_TS: &str = "export class Kit {\n  run() {}\n  get() {}\n}\n";

const OTHER_TS: &str = "export class Other {\n  run() {}\n  get() {}\n}\n";

const RUNNER_TS: &str = "export interface Runner {\n  run(): void;\n}\n\
    export abstract class Base {\n  abstract run(): void;\n}\n";

const APP_TS: &str = r#"import { Kit } from './kit';
import { Runner, Base } from './runner';
import type { Kit as OnlyType } from './kit';
import { External } from 'outside';

export class Declared { repo: Kit; go() { this.repo.run(); } }
export class Maybe { repo?: Kit | null; go() { this.repo?.get(); } }
export class Private { #repo = new Kit(); go() { this.#repo.get(); } }
export class Param { constructor(private readonly repo: Kit) {} go() { this.repo!.get(); } }
export class Assigned { repo; constructor() { this.repo = new Kit(); } go() { this.repo.run(); } }
export class Passed { repo; constructor(repo: Kit) { this.repo = repo; } go() { this.repo.run(); } }
export class Store { repo: Kit; }
export class Below extends Store { go() { this.repo.run(); } }
export function param(client: Kit) { client.run(); }
export function chained(client?: Kit) { client?.get(); }
export function asserted(client: Kit | undefined) { client!.get(); }
export function local() { const kit: Kit = make(); kit.run(); }
export function face(runner: Runner) { runner.run(); }
export function abstractly(base: Base) { base.run(); }

export class Union { repo: Kit | Other; go() { this.repo.run(); } }
export class Outsider { repo: External; go() { this.repo.run(); } }
export class Generic<Kit> { repo: Kit; go() { this.repo.run(); } }
export class Reset { repo = new Kit(); reset(x) { this.repo = x; } go() { this.repo.run(); } }
export class Typeonly { repo: OnlyType; go() { this.repo.run(); } }
export class Stat { repo: Kit; static go() { this.repo.run(); } }
export class Plain { repo: Kit; go() { function inner() { this.repo.run(); } } }
export class Deep { a: Kit; go() { this.a.b.run(); } }
export function generic<Kit>(x: Kit) { x.run(); }
export function partial(x: Partial<Kit>) { x.run(); }
"#;

const TS_LINKS: [&str; 14] = [
    "app.ts:Assigned.go -> kit.ts:Kit.run",
    "app.ts:Below.go -> kit.ts:Kit.run",
    "app.ts:Declared.go -> kit.ts:Kit.run",
    "app.ts:Maybe.go -> kit.ts:Kit.get",
    "app.ts:Param.go -> kit.ts:Kit.get",
    "app.ts:Passed.go -> kit.ts:Kit.run",
    "app.ts:Private.go -> kit.ts:Kit.get",
    "app.ts:Typeonly.go -> kit.ts:Kit.run",
    "app.ts:abstractly -> runner.ts:Base.run",
    "app.ts:asserted -> kit.ts:Kit.get",
    "app.ts:chained -> kit.ts:Kit.get",
    "app.ts:face -> runner.ts:Runner.run",
    "app.ts:local -> kit.ts:Kit.run",
    "app.ts:param -> kit.ts:Kit.run",
];

fn write(root: &Path, path: &str, content: &str) {
    let path = root.join(path);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, content).unwrap();
}

fn ledgerful(root: &Path, args: &[&str]) {
    let (stdout, stderr, code) = run_cli_isolated(root, args);
    assert_eq!(code, 0, "{args:?}: stdout={stdout} stderr={stderr}");
}

fn project(files: &[(&str, &str)]) -> (TempDir, PathBuf) {
    let tmp = tempdir().unwrap();
    let root = nested_repo_root(tmp.path());
    setup_git_repo(&root);
    write(&root, ".git/info/exclude", "home/\n.ledgerful/\n");
    for (path, content) in files {
        write(&root, path, content);
    }
    git_add_and_commit(&root, "initial");
    ledgerful(&root, &["init"]);
    ledgerful(&root, &["index", "--analyze-graph"]);
    (tmp, root)
}

fn rows(root: &Path, sql: &str) -> Vec<String> {
    let conn = rusqlite::Connection::open(root.join(".ledgerful").join("state").join("ledger.db"))
        .unwrap();
    let mut statement = conn.prepare(sql).unwrap();
    let mut rows: Vec<String> = statement
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    rows.sort();
    rows
}

/// `file:caller -> file:callee` of every link to a `run` or `get`.
fn links(root: &Path) -> Vec<String> {
    rows(
        root,
        "SELECT DISTINCT f.file_path || ':' || s.qualified_name || ' -> ' \
                || g.file_path || ':' || c.qualified_name \
         FROM structural_edges e \
         JOIN project_symbols s ON s.id = e.caller_symbol_id \
         JOIN project_files f ON f.id = e.caller_file_id \
         JOIN project_symbols c ON c.id = e.callee_symbol_id \
         JOIN project_files g ON g.id = e.callee_file_id \
         WHERE c.symbol_name IN ('run', 'get')",
    )
}

#[test]
#[allow(non_snake_case)]
fn a_field_or_typed_parameter_of_python_calls_the_method_of_its_class__slow() {
    let (_tmp, root) = project(&[
        ("kit.py", KIT_PY),
        ("other.py", OTHER_PY),
        ("iface.py", IFACE_PY),
        ("app.py", APP_PY),
    ]);
    assert_eq!(links(&root), PY_LINKS);
}

#[test]
#[allow(non_snake_case)]
fn a_field_or_typed_parameter_of_a_script_calls_the_method_of_its_class__slow() {
    let (_tmp, root) = project(&[
        ("kit.ts", KIT_TS),
        ("other.ts", OTHER_TS),
        ("runner.ts", RUNNER_TS),
        ("app.ts", APP_TS),
    ]);
    assert_eq!(links(&root), TS_LINKS);
}

#[test]
#[allow(non_snake_case)]
fn a_miss_on_a_field_is_not_linked_to_the_only_method_of_the_name__slow() {
    let kit = "class Unrelated:\n    def run(self):\n        pass\n";
    let app = "from outside import External\n\n\
        class App:\n    def __init__(self):\n        self.db = External()\n\n    \
        def go(self, kit: External):\n        self.db.run()\n        kit.run()\n";
    let script = "export class Unrelated { run() {} }\n";
    let user = "import { External } from 'outside';\n\
        export class Use { repo: External; go() { this.repo.run(); } }\n";
    let (_tmp, root) = project(&[
        ("kit.py", kit),
        ("app.py", app),
        ("kit.ts", script),
        ("user.ts", user),
    ]);
    assert_eq!(links(&root), Vec::<String>::new());
    let stored = "SELECT unresolved_callee || ' ' || resolution_status FROM structural_edges \
                  WHERE unresolved_callee LIKE '%.run'";
    assert_eq!(
        rows(&root, stored),
        [
            "kit.run UNRESOLVED",
            "self.db.run UNRESOLVED",
            "this.repo.run UNRESOLVED",
        ]
    );
}

#[test]
#[allow(non_snake_case)]
fn an_incremental_index_of_fields_links_as_a_full_one__slow() {
    let app = "from kit import Kit\n\n\
        class App:\n    def __init__(self, db: Kit):\n        self.db = db\n\n    \
        def go(self):\n        self.db.run()\n";
    let plain = KIT_PY;
    let wrapped = format!("@register\n{plain}");
    let without = "class Kit:\n    def stop(self):\n        pass\n";
    let linked = ["app.py:App.go -> kit.py:Kit.run"];
    let (_tmp, root) = project(&[
        ("kit.py", &wrapped),
        ("app.py", app),
        ("other.py", OTHER_PY),
    ]);
    assert_eq!(links(&root), Vec::<String>::new());

    for (content, expected) in [
        (plain, &linked[..]),
        (wrapped.as_str(), &[][..]),
        (plain, &linked[..]),
        (without, &[][..]),
        (plain, &linked[..]),
    ] {
        write(&root, "kit.py", content);
        ledgerful(&root, &["index", "--incremental"]);
        assert_eq!(links(&root), expected, "incremental: {content}");
        ledgerful(&root, &["index", "--analyze-graph"]);
        assert_eq!(links(&root), expected, "full: {content}");
    }
}

#[test]
#[allow(non_snake_case)]
fn an_incremental_index_of_an_interface_links_as_a_full_one__slow() {
    let app = "import { Runner } from './runner';\n\
        export class App { constructor(private runner: Runner) {} go() { this.runner.run(); } }\n";
    let exported = "export interface Runner {\n  run(): void;\n}\n";
    let listed = "interface Own {\n  run(): void;\n}\nexport { Own as Runner };\n";
    let without = "export interface Runner {\n  stop(): void;\n}\n";
    let linked = ["app.ts:App.go -> runner.ts:Runner.run"];
    let own = ["app.ts:App.go -> runner.ts:Own.run"];
    let (_tmp, root) = project(&[
        ("runner.ts", exported),
        ("app.ts", app),
        ("other.ts", OTHER_TS),
    ]);
    assert_eq!(links(&root), linked);

    for (content, expected) in [
        (without, &[][..]),
        (listed, &own[..]),
        (exported, &linked[..]),
    ] {
        write(&root, "runner.ts", content);
        ledgerful(&root, &["index", "--incremental"]);
        assert_eq!(links(&root), expected, "incremental: {content}");
        ledgerful(&root, &["index", "--analyze-graph"]);
        assert_eq!(links(&root), expected, "full: {content}");
    }
}

/// Calls that are stored by the method name alone, on a sure field, on an unsure
/// one and on a parameter.
const BARE_TS: &str = r#"import { Kit } from './kit';

export class Sure {
  repo: Kit;
  #own = new Kit();
  optional() { this.repo?.run(); }
  private_() { this.#own.run(); }
}
export function asserted(client: Kit) { client!.run(); }
export class Unsure {
  repo;
  #own;
  reset(x) { this.repo = x; this.#own = x; }
  optional_unsure() { this.repo?.run(); }
  private_unsure() { this.#own.run(); }
}
export function asserted_unsure(client) { client!.run(); }
"#;

#[test]
#[allow(non_snake_case)]
fn a_call_stored_by_its_method_name_goes_to_the_sure_class_first__slow() {
    let (_tmp, root) = project(&[
        ("kit.ts", KIT_TS),
        ("other.ts", OTHER_TS),
        ("app.ts", BARE_TS),
    ]);
    assert_eq!(
        links(&root),
        [
            "app.ts:Sure.optional -> kit.ts:Kit.run",
            "app.ts:Sure.private_ -> kit.ts:Kit.run",
            "app.ts:asserted -> kit.ts:Kit.run",
        ]
    );
    let stored = "SELECT s.qualified_name || ' ' || e.unresolved_callee || ' ' \
                         || e.resolution_status \
                  FROM structural_edges e \
                  JOIN project_symbols s ON s.id = e.caller_symbol_id \
                  WHERE e.unresolved_callee = 'run'";
    assert_eq!(
        rows(&root, stored),
        [
            "Unsure.optional_unsure run AMBIGUOUS",
            "Unsure.private_unsure run AMBIGUOUS",
            "asserted_unsure run AMBIGUOUS",
        ]
    );
}

/// With one method of the name, a call that is stored by it keeps the link by
/// name where the class is not sure.
#[test]
#[allow(non_snake_case)]
fn a_call_stored_by_its_method_name_keeps_the_answer_by_name__slow() {
    let unrelated = "export class Unrelated { run() {} }\n";
    let app = "import { External } from 'outside';\n\
        export class Use {\n\
        repo: External;\n\
        #own: External;\n\
        optional() { this.repo?.run(); }\n\
        private_() { this.#own.run(); }\n\
        }\n\
        export function asserted(client: External) { client!.run(); }\n";
    let (_tmp, root) = project(&[("kit.ts", unrelated), ("app.ts", app)]);
    assert_eq!(
        links(&root),
        [
            "app.ts:Use.optional -> kit.ts:Unrelated.run",
            "app.ts:Use.private_ -> kit.ts:Unrelated.run",
            "app.ts:asserted -> kit.ts:Unrelated.run",
        ]
    );
}

/// Every way to import or pass on a name as a type only.
const TYPED_TS: &str = r#"import type { Kit } from './kit';
import { type Other } from './other';
import type Main from './main';
import type { Kit as Passed, Own, Face } from './barrel';

export function named(a: Kit) { a.run(); }
export function inline(b: Other) { b.run(); }
export function by_default(c: Main) { c.run(); }
export function passed(d: Passed) { d.run(); }
export function own(e: Own) { e.run(); }
export function face(f: Face) { f.run(); }
export function value() { const g = new Kit(); g.run(); }
"#;

const MAIN_TS: &str = "export default class Main {\n  run() {}\n}\n";

const BARREL_TS: &str = "import type { Kit as Taken } from './kit';\n\
    export { Taken as Kit };\n\
    class Local { run() {} }\n\
    export type { Local as Own };\n\
    export type { Runner as Face } from './runner';\n";

#[test]
#[allow(non_snake_case)]
fn a_type_only_import_counts_for_a_written_type_only__slow() {
    let (_tmp, root) = project(&[
        ("kit.ts", KIT_TS),
        ("other.ts", OTHER_TS),
        ("main.ts", MAIN_TS),
        ("runner.ts", RUNNER_TS),
        ("barrel.ts", BARREL_TS),
        ("app.ts", TYPED_TS),
    ]);
    assert_eq!(
        links(&root),
        [
            "app.ts:by_default -> main.ts:Main.run",
            "app.ts:face -> runner.ts:Runner.run",
            "app.ts:inline -> other.ts:Other.run",
            "app.ts:named -> kit.ts:Kit.run",
            "app.ts:own -> barrel.ts:Local.run",
            "app.ts:passed -> kit.ts:Kit.run",
        ]
    );
}

/// The only import of the class file is `import type`.
#[test]
#[allow(non_snake_case)]
fn an_incremental_index_follows_a_type_only_import__slow() {
    let app = "import type { Kit } from './kit';\n\
        export function go(kit: Kit) { kit.run(); }\n";
    let without = "export class Kit {\n  stop() {}\n}\n";
    let linked = ["app.ts:go -> kit.ts:Kit.run"];
    let (_tmp, root) = project(&[("kit.ts", without), ("app.ts", app), ("other.ts", OTHER_TS)]);
    assert_eq!(links(&root), Vec::<String>::new());

    for (content, expected) in [
        (KIT_TS, &linked[..]),
        (without, &[][..]),
        (KIT_TS, &linked[..]),
    ] {
        write(&root, "kit.ts", content);
        ledgerful(&root, &["index", "--incremental"]);
        assert_eq!(links(&root), expected, "incremental: {content}");
        ledgerful(&root, &["index", "--analyze-graph"]);
        assert_eq!(links(&root), expected, "full: {content}");
    }
}

/// None of these files has a `this`, a `super` or a `new`.
#[test]
#[allow(non_snake_case)]
fn a_typed_parameter_reaches_the_method_of_a_class_above__slow() {
    let local = "export class Above { run() {} }\n\
        export class Below extends Above {}\n\
        export function near(kit: Below) { kit.run(); }\n";
    let taken = "import { Kit } from './kit';\n\
        export class Under extends Kit {}\n\
        export function far(kit: Under) { kit.run(); }\n";
    let fixed = "export class Fixed { static run() {} }\n\
        export function never(kit: Fixed) { kit.run(); }\n";
    let (_tmp, root) = project(&[
        ("kit.ts", KIT_TS),
        ("local.ts", local),
        ("taken.ts", taken),
        ("fixed.ts", fixed),
    ]);
    assert_eq!(
        links(&root),
        [
            "local.ts:near -> local.ts:Above.run",
            "taken.ts:far -> kit.ts:Kit.run",
        ]
    );
}

#[test]
#[allow(non_snake_case)]
fn a_field_of_a_plain_script_class_calls_the_method_of_its_class__slow() {
    let app = "import { Kit } from './kit.js';\n\
        export class Store {\n\
        constructor() { this.kit = new Kit(); }\n\
        go() { this.kit.run(); }\n\
        }\n";
    let kit = "export class Kit {\n  run() {}\n}\n";
    let other = "export class Other {\n  run() {}\n}\n";
    let (_tmp, root) = project(&[("kit.js", kit), ("other.js", other), ("app.js", app)]);
    assert_eq!(links(&root), ["app.js:Store.go -> kit.js:Kit.run"]);
}
