//! 0900: names behind `export * as` and a namespace are linked, and a name on
//! the prototype of a class stops the search above it.

use crate::common::{git_add_and_commit, nested_repo_root, run_cli_isolated, setup_git_repo};
use std::fs;
use std::path::{Path, PathBuf};
use tempfile::{TempDir, tempdir};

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

/// `file:caller -> file:callee` of every link to one of the functions that the
/// tests ask for.
fn links(root: &Path) -> Vec<String> {
    let conn = rusqlite::Connection::open(root.join(".ledgerful").join("state").join("ledger.db"))
        .unwrap();
    let mut statement = conn
        .prepare(
            "SELECT DISTINCT f.file_path || ':' || s.qualified_name || ' -> ' \
                    || g.file_path || ':' || c.qualified_name \
             FROM structural_edges e \
             JOIN project_symbols s ON s.id = e.caller_symbol_id \
             JOIN project_files f ON f.id = e.caller_file_id \
             JOIN project_symbols c ON c.id = e.callee_symbol_id \
             JOIN project_files g ON g.id = e.callee_file_id \
             WHERE c.symbol_name IN ('clean', 'make', 'text', 'twice', 'run')",
        )
        .unwrap();
    let mut rows: Vec<String> = statement
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    rows.sort();
    rows
}

/// Functions of the same names as those asked for, so that a name alone says
/// nothing.
const TWIN: &str = "export function clean() {}
export function make() {}
export function text() {}
export function twice() {}
export class Twin {
  run() {}
}
";

#[test]
#[allow(non_snake_case)]
fn a_module_given_as_a_name_is_followed__slow() {
    let (_tmp, root) = project(&[
        ("src/twin.ts", TWIN),
        ("src/util.ts", "export function clean() {}\n"),
        ("src/types.ts", "export function make() {}\n"),
        (
            "src/index.ts",
            "export * as util from './util';\nexport type * as kinds from './types';\n",
        ),
        (
            "src/app.ts",
            "import { util, kinds } from './index';\n\
             export function given() {\n  util.clean();\n}\n\
             export function typed() {\n  kinds.make();\n}\n",
        ),
    ]);
    assert_eq!(
        links(&root),
        ["src/app.ts:given -> src/util.ts:clean"],
        "types give nothing"
    );
}

const SPACE: &str = "export namespace errors {
  export function make() {}
  export const text = () => 1;
}
export function inside() {
  errors.make();
}
";

#[test]
#[allow(non_snake_case)]
fn the_exported_functions_of_a_namespace_are_linked__slow() {
    let (_tmp, root) = project(&[
        ("src/twin.ts", TWIN),
        ("src/errors.ts", SPACE),
        ("src/index.ts", "export * from './errors';\n"),
        (
            "src/app.ts",
            "import { errors } from './errors';\n\
             export function made() {\n  errors.make();\n}\n\
             export function told() {\n  errors.text();\n}\n",
        ),
        (
            "src/barrel.ts",
            "import { errors } from './index';\n\
             export function far() {\n  errors.make();\n}\n",
        ),
    ]);
    assert_eq!(
        links(&root),
        [
            "src/app.ts:made -> src/errors.ts:make",
            "src/app.ts:told -> src/errors.ts:text",
            "src/barrel.ts:far -> src/errors.ts:make",
            "src/errors.ts:inside -> src/errors.ts:make",
        ]
    );
}

#[test]
#[allow(non_snake_case)]
fn a_namespace_that_is_not_sure_gives_nothing__slow() {
    let (_tmp, root) = project(&[
        ("src/twin.ts", TWIN),
        // The file has one row for both functions.
        (
            "src/both.ts",
            "function make() {}\nexport namespace both {\n  export function make() {}\n}\n",
        ),
        (
            "src/nested.ts",
            "export namespace outer {\n  export namespace inner {\n    export function text() {}\n  }\n}\n",
        ),
        (
            "src/merged.ts",
            "export function merged() {}\nexport namespace merged {\n  export function twice() {}\n}\n",
        ),
        (
            "src/hidden.ts",
            "export namespace hidden {\n  function clean() {}\n}\n",
        ),
        (
            "src/app.ts",
            "import { both } from './both';\n\
             import { outer } from './nested';\n\
             import { merged } from './merged';\n\
             import { hidden } from './hidden';\n\
             export function calls() {\n\
             \x20 both.make();\n\
             \x20 outer.inner.text();\n\
             \x20 merged.twice();\n\
             \x20 hidden.clean();\n\
             }\n",
        ),
    ]);
    let found = links(&root);
    assert!(found.is_empty(), "{found:?}");
}

#[test]
#[allow(non_snake_case)]
fn a_name_on_the_prototype_stops_the_search_above__slow() {
    let kit = "import { Base } from './base';
function other() {}
export class Kit extends Base {
  go() {
    this.run();
  }
}
(Kit.prototype as any).run = other;
export function here() {
  new Kit().run();
}
";
    let (_tmp, root) = project(&[
        ("src/twin.ts", TWIN),
        ("src/base.ts", "export class Base {\n  run() {}\n}\n"),
        ("src/kit.ts", kit),
        (
            "src/mixed.ts",
            "import { Base } from './base';\n\
             export class Mixed extends Base {}\n\
             Object.assign(Mixed.prototype, {});\n",
        ),
        (
            "src/own.js",
            "import { Base } from './base';\n\
             export class Own extends Base {}\n\
             Own.prototype.run = function () {};\n",
        ),
        (
            "src/plain.ts",
            "import { Base } from './base';\nexport class Plain extends Base {}\n",
        ),
        (
            "src/app.ts",
            "import { Kit } from './kit';\n\
             import { Mixed } from './mixed';\n\
             import { Own } from './own';\n\
             import { Plain } from './plain';\n\
             export function replaced() {\n  new Kit().run();\n}\n\
             export function mixed() {\n  new Mixed().run();\n}\n\
             export function written() {\n  new Own().run();\n}\n\
             export function plain() {\n  new Plain().run();\n}\n",
        ),
    ]);
    assert_eq!(
        links(&root),
        [
            "src/app.ts:plain -> src/base.ts:Base.run",
            "src/app.ts:written -> src/own.js:Own.run",
        ]
    );
}

/// Here `run` is the only method of the name, which a call on an object that
/// nothing tells goes to.
#[test]
#[allow(non_snake_case)]
fn a_name_that_a_class_holds_is_no_other_method__slow() {
    let (_tmp, root) = project(&[
        ("src/base.ts", "export class Base {\n  run() {}\n}\n"),
        (
            "src/kit.ts",
            "import { Base } from './base';\n\
             function other() {}\n\
             export class Kit extends Base {}\n\
             (Kit.prototype as any).run = other;\n\
             export class Fit extends Base {\n  run = other;\n}\n\
             export function here() {\n  new Kit().run();\n}\n",
        ),
        (
            "src/app.ts",
            "import { Fit, Kit } from './kit';\n\
             export function prototype() {\n  new Kit().run();\n}\n\
             export function field() {\n  new Fit().run();\n}\n\
             export function unknown(make: any) {\n  make[0].run();\n}\n",
        ),
    ]);
    assert_eq!(links(&root), ["src/app.ts:unknown -> src/base.ts:Base.run"]);
}
