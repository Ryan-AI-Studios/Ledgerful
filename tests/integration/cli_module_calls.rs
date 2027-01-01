//! 0803: a call through the name of a module, `lib.work()`, goes to the function
//! of that module, and to nothing when the name is something else there.

use crate::common::{git_add_and_commit, nested_repo_root, run_cli_isolated, setup_git_repo};
use std::fs;
use std::path::{Path, PathBuf};
use tempfile::{TempDir, tempdir};

const PY_LIB: &str = "\
def work(): pass
def deco(f=None): return f


class K:
    def meth(self): pass
";

const PY_APP: &str = "\
from pkg import lib
from pkg import barrel
import pkg.lib
import pkg.lib as pl
from pkg import lib as rel

def a1(): lib.work()
def a2(): map(lib.work, [])
def a3(): pkg.lib.work()
def a4(): pl.work()
def a5(): rel.work()
def a6():
    from pkg import core
    core.inner()
def a7(): barrel.inner()
def a8(): barrel.work()

@lib.deco
def d1(): pass

@pl.deco(1)
def d2(): pass

lib.work()
";

const PY_NEG: &str = "\
import logging
import requests
from pkg import lib

def n1(lib): lib.work()
def n2():
    lib = make()
    lib.work()
def n3(): logging.info('x')
def n4(): requests.get('u')
def n5(): lib.missing()
def n6(): lib.K()
def n7():
    for lib in all():
        map(lib.work, [])
def n8():
    k = lib.K()
    k.meth()
";

const TS_M: &str = "\
export function run() {}
export function other() {}
function hidden() {}
";

const TS_BARREL: &str = "\
export { run as go } from './m';
export * from './m';
";

const CJS: &str = "\
function go() {}
module.exports = { go };
module.exports.far = function () {};
";

const TS_USE: &str = "\
import * as ns from './m';
import * as b from './barrel';
import req = require('./m');
const c = require('./c');

export function s1() { ns.run(); }
export function s2(v: any[]) { v.map(ns.run); }
export function s3() { req.run(); }
export function s4() { b.go(); b.other(); }
export function s5() { c.go(); c.far(); }
export function s6(v: any[]) { v.map(c.go); }
ns.run();
";

const TS_NEG: &str = "\
import * as ns from './m';
import * as React from 'react';

export function n1(ns: any) { ns.run(); }
export function n2() { const ns = make(); ns.run(); }
export function n3() { ns.hidden(); }
export function n4() { React.run(); }
export function n5(v: any) { const ns = v; v.map(ns.run); }
";

fn write(root: &Path, path: &str, content: &str) {
    let path = root.join(path);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, content).unwrap();
}

fn ledgerful(root: &Path, args: &[&str]) {
    let (stdout, stderr, code) = run_cli_isolated(root, args);
    assert_eq!(code, 0, "{args:?}: stdout={stdout} stderr={stderr}");
}

/// A repository of `files`, indexed.
fn indexed(files: &[(&str, &str)]) -> (TempDir, PathBuf) {
    let tmp = tempdir().unwrap();
    let root = nested_repo_root(tmp.path());
    setup_git_repo(&root);
    // The synthetic home of the child processes lives inside the repository.
    write(&root, ".git/info/exclude", "home/\n");
    for (path, content) in files {
        write(&root, path, content);
    }
    git_add_and_commit(&root, "initial");
    ledgerful(&root, &["init"]);
    ledgerful(&root, &["index", "--analyze-graph"]);
    (tmp, root)
}

/// The links of the calls and names of the file `from`, and its uses outside
/// any function.
fn links(root: &Path, from: &str) -> Vec<String> {
    let conn = rusqlite::Connection::open(root.join(".ledgerful").join("state").join("ledger.db"))
        .unwrap();
    let mut statement = conn
        .prepare(
            "SELECT s.symbol_name || ' -> ' || g.file_path || ':' || c.symbol_name \
             FROM structural_edges e \
             JOIN project_symbols s ON s.id = e.caller_symbol_id \
             JOIN project_files f ON f.id = e.caller_file_id \
             JOIN project_symbols c ON c.id = e.callee_symbol_id \
             JOIN project_files g ON g.id = c.file_id \
             WHERE f.file_path = ?1 \
             UNION \
             SELECT 'uses ' || g.file_path || ':' || c.symbol_name \
             FROM file_uses u \
             JOIN project_files f ON f.id = u.file_id \
             JOIN project_symbols c ON c.id = u.callee_symbol_id \
             JOIN project_files g ON g.id = c.file_id \
             WHERE f.file_path = ?1 \
             ORDER BY 1",
        )
        .unwrap();
    statement
        .query_map([from], |row| row.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

#[test]
#[allow(non_snake_case)]
fn a_python_call_through_a_module_is_linked__slow() {
    let (_tmp, root) = indexed(&[
        ("pkg/__init__.py", ""),
        ("pkg/lib.py", PY_LIB),
        ("pkg/core.py", "def inner(): pass\n"),
        (
            "pkg/barrel.py",
            "from .core import inner\nfrom .lib import *\n",
        ),
        ("app.py", PY_APP),
        ("neg.py", PY_NEG),
        // Files with the names of modules from outside.
        ("app/logging.py", "def info(x): pass\n"),
        (
            "app/main.py",
            "import logging\ndef m1(): logging.info('x')\n",
        ),
        ("tools/requests.py", "def get(x): pass\n"),
    ]);

    assert_eq!(
        links(&root, "app.py"),
        [
            "a1 -> pkg/lib.py:work",
            "a2 -> pkg/lib.py:work",
            "a3 -> pkg/lib.py:work",
            "a4 -> pkg/lib.py:work",
            "a5 -> pkg/lib.py:work",
            "a6 -> pkg/core.py:inner",
            "a7 -> pkg/core.py:inner",
            "a8 -> pkg/lib.py:work",
            "uses pkg/lib.py:deco",
            "uses pkg/lib.py:work",
        ]
    );
    // The class has no `__init__`, so the calls go to the class itself (0899),
    // and the method on the object is that of the class behind the module (0904).
    assert_eq!(
        links(&root, "neg.py"),
        [
            "n6 -> pkg/lib.py:K",
            "n8 -> pkg/lib.py:K",
            "n8 -> pkg/lib.py:meth"
        ]
    );
    assert_eq!(links(&root, "app/main.py"), Vec::<String>::new());

    // Only the module between changes: the caller is not read again, and its
    // call follows.
    write(&root, "pkg/other.py", "def inner(): pass\n");
    write(
        &root,
        "pkg/barrel.py",
        "from .other import inner\nfrom .lib import *\n",
    );
    ledgerful(&root, &["index", "--incremental"]);
    assert!(
        links(&root, "app.py").contains(&"a7 -> pkg/other.py:inner".to_string()),
        "{:?}",
        links(&root, "app.py")
    );
}

#[test]
#[allow(non_snake_case)]
fn a_script_call_through_a_module_is_linked__slow() {
    let (_tmp, root) = indexed(&[
        ("m.ts", TS_M),
        ("barrel.ts", TS_BARREL),
        ("c.js", CJS),
        ("use.ts", TS_USE),
        ("neg.ts", TS_NEG),
    ]);

    assert_eq!(
        links(&root, "use.ts"),
        [
            "s1 -> m.ts:run",
            "s2 -> m.ts:run",
            "s3 -> m.ts:run",
            "s4 -> m.ts:other",
            "s4 -> m.ts:run",
            "s5 -> c.js:far",
            "s5 -> c.js:go",
            "s6 -> c.js:go",
            "uses m.ts:run",
        ]
    );
    assert_eq!(links(&root, "neg.ts"), Vec::<String>::new());
}
