//! 0802: generators, function expressions and `exports.name = ..` are functions:
//! they have a symbol, and a call or a use of one is linked as for an arrow
//! function.

use crate::common::{git_add_and_commit, nested_repo_root, run_cli_isolated, setup_git_repo};
use std::fs;
use tempfile::{TempDir, tempdir};

/// Each form, called and handed over in its own file.
const ESM: &str = "\
export const named = function other(n: number) { return n; };
export const anon = function () {};
export var old = function () {};
export const gen = function* () {};
export const waits = async function () {};
export function* walk() {}
export async function* pages() {}
export function inFile() { named(1); anon(); old(); gen(); waits(); walk(); pages(); }
export function handed(v: any[]) {
  v.map(named); v.map(anon); v.map(old); v.map(gen); v.map(waits); v.map(walk); v.map(pages);
}
";

/// The same, imported.
const USE: &str = "\
import { named, anon, old, gen, waits, walk, pages } from './esm';
export function imported() { named(1); anon(); old(); gen(); waits(); walk(); pages(); }
export function handing(v: any[]) {
  v.map(named); v.map(anon); v.map(old); v.map(gen); v.map(waits); v.map(walk); v.map(pages);
}
";

/// Callers that are such forms.
const HOSTS: &str = "\
import { walk } from './esm';
export default function* () { walk(); }
class Box { run = function () { walk(); }; }
export function outer() {
  const h = function () { walk(); };
  h();
}
";

const CJS: &str = "\
function helper() {}
exports.go = function go() {};
module.exports.far = function () { helper(); };
exports.near = () => 1;
exports.star = function* () {};
function kept() {}
exports.kept = function () { helper(); };
exports.again = async function () { go(); far(); };
Foo.prototype.bar = function () {};
const o = { m: function () {} };
this.baz = function () {};
obj.qux = function () {};
function inner() { exports.deep = function () {}; }
";

const NEED: &str = "\
const { go, far, near, star, kept } = require('./cjs');
function required() { go(); far(); near(); star(); kept(); }
function handing(v) { v.map(go); v.map(far); }
function member() { require('./cjs').go(); }
";

/// A function of `exports` does not stand for the name in its own file.
const WRAP: &str = "\
const { near } = require('./cjs');
exports.near = function () { return near(); };
";

fn indexed(files: &[(&str, &str)]) -> (TempDir, rusqlite::Connection) {
    let tmp = tempdir().unwrap();
    let root = nested_repo_root(tmp.path());
    setup_git_repo(&root);
    let write = |path: &str, content: &str| {
        let path = root.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    };
    // The synthetic home of the child processes lives inside the repository.
    write(".git/info/exclude", "home/\n");
    for (path, content) in files {
        write(path, content);
    }
    git_add_and_commit(&root, "initial");
    for args in [&["init"][..], &["index", "--analyze-graph"][..]] {
        let (stdout, stderr, code) = run_cli_isolated(&root, args);
        assert_eq!(code, 0, "{args:?}: stdout={stdout} stderr={stderr}");
    }
    let conn = rusqlite::Connection::open(root.join(".ledgerful").join("state").join("ledger.db"))
        .unwrap();
    (tmp, conn)
}

fn rows(conn: &rusqlite::Connection, sql: &str) -> Vec<String> {
    let mut statement = conn.prepare(sql).unwrap();
    statement
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

#[test]
#[allow(non_snake_case)]
fn every_function_form_is_a_function_and_is_linked__slow() {
    let (_tmp, conn) = indexed(&[
        ("esm.ts", ESM),
        ("use.ts", USE),
        ("hosts.ts", HOSTS),
        ("cjs.js", CJS),
        ("need.js", NEED),
        ("wrap.js", WRAP),
    ]);

    let symbols = rows(
        &conn,
        "SELECT s.symbol_name || '@' || s.line_start \
                || CASE WHEN s.is_public THEN ' pub' ELSE '' END \
         FROM project_symbols s JOIN project_files f ON f.id = s.file_id \
         WHERE f.file_path = 'cjs.js' AND s.symbol_kind = 'Function' \
         ORDER BY s.line_start",
    );
    assert_eq!(
        symbols,
        [
            "helper@1",
            "go@2 pub",
            "far@3 pub",
            "near@4 pub",
            "star@5 pub",
            "kept@6",
            "again@8 pub",
            "inner@13",
        ]
    );

    let links = rows(
        &conn,
        "SELECT f.file_path || ':' || s.symbol_name || ' -> ' || g.file_path || ':' \
                || c.line_start \
         FROM structural_edges e \
         JOIN project_symbols s ON s.id = e.caller_symbol_id \
         JOIN project_files f ON f.id = e.caller_file_id \
         JOIN project_symbols c ON c.id = e.callee_symbol_id \
         JOIN project_files g ON g.id = c.file_id \
         UNION \
         SELECT f.file_path || ' uses ' || g.file_path || ':' || c.line_start \
         FROM file_uses u \
         JOIN project_files f ON f.id = u.file_id \
         JOIN project_symbols c ON c.id = u.callee_symbol_id \
         JOIN project_files g ON g.id = c.file_id \
         ORDER BY 1",
    );
    let mut expected = Vec::new();
    for caller in [
        "esm.ts:inFile",
        "esm.ts:handed",
        "use.ts:imported",
        "use.ts:handing",
    ] {
        expected.extend((1..=7).map(|line| format!("{caller} -> esm.ts:{line}")));
    }
    expected.extend(
        [
            "hosts.ts:default -> esm.ts:6",
            "hosts.ts:run -> esm.ts:6",
            "hosts.ts:h -> esm.ts:6",
            "hosts.ts:outer -> hosts.ts:5",
            "cjs.js:far -> cjs.js:1",
            // `exports.kept` gives no row, so its body is code of the file.
            "cjs.js uses cjs.js:1",
            "need.js:required -> cjs.js:2",
            "need.js:required -> cjs.js:3",
            "need.js:required -> cjs.js:4",
            "need.js:required -> cjs.js:5",
            "need.js:required -> cjs.js:6",
            "need.js:handing -> cjs.js:2",
            "need.js:handing -> cjs.js:3",
            "need.js:member -> cjs.js:2",
            "wrap.js:near -> cjs.js:4",
        ]
        .map(str::to_string),
    );
    expected.sort();
    assert_eq!(links, expected);

    let scored = rows(
        &conn,
        "SELECT s.symbol_name FROM project_symbols s \
         JOIN project_files f ON f.id = s.file_id \
         WHERE f.file_path = 'esm.ts' AND s.cyclomatic_complexity IS NOT NULL \
         ORDER BY s.line_start",
    );
    assert_eq!(
        scored,
        [
            "named", "anon", "old", "gen", "waits", "walk", "pages", "inFile", "handed"
        ]
    );
}
