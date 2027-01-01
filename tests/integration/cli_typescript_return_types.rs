//! 0907: a TypeScript call goes where the written return type of a function or
//! the written type of a variable says, and a call on a call or a construction
//! is no longer given to the only method of the project with the name.

use crate::common::{git_add_and_commit, nested_repo_root, run_cli_isolated, setup_git_repo};
use std::fs;
use std::path::{Path, PathBuf};
use tempfile::{TempDir, tempdir};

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

fn indexed(files: &[(&str, &str)]) -> (TempDir, PathBuf) {
    let tmp = tempdir().unwrap();
    let root = nested_repo_root(tmp.path());
    setup_git_repo(&root);
    write(&root, ".git/info/exclude", "home/\n.ledgerful/\n");
    for (path, content) in files {
        write(&root, path, content);
    }
    git_add_and_commit(&root, "base");
    ledgerful(&root, &["init"]);
    ledgerful(&root, &["index", "--analyze-graph"]);
    (tmp, root)
}

fn database(root: &Path) -> rusqlite::Connection {
    rusqlite::Connection::open(root.join(".ledgerful").join("state").join("ledger.db")).unwrap()
}

/// `caller -> file:callee` of every link to one of the methods asked about.
fn links(root: &Path) -> Vec<String> {
    let conn = database(root);
    let mut statement = conn
        .prepare(
            "SELECT DISTINCT s.qualified_name || ' -> ' || g.file_path || ':' \
             || c.qualified_name FROM structural_edges e \
             JOIN project_symbols s ON s.id = e.caller_symbol_id \
             JOIN project_symbols c ON c.id = e.callee_symbol_id \
             JOIN project_files g ON g.id = c.file_id \
             WHERE c.symbol_name IN ('only', 'rank', 'near', 'send', 'cursor', 'me')",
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

const LIB: &str = r#"import type { Far } from './far';

export class Search {
  only(): void {}
  rank(): this {
    return this;
  }
}
export class Sub extends Search {
  near(): void {}
}
export class Db {
  static create(): Db {
    return new Db();
  }
  cursor(): Search {
    return new Search();
  }
  open = async (): Promise<Search> => new Search();
}
export interface Port {
  send(): void;
}
export function port(): Port {
  return null as any;
}
export function make(): Search {
  return new Search();
}
export const arrow = (): Search => new Search();
export async function later(): Promise<Search> {
  return new Search();
}
export function far(): Far {
  return null as any;
}
export function over(a: string): Search;
export function over(a: number): Search;
export function over(a: any): Search {
  return new Search();
}
export function mixed(a: string): Search;
export function mixed(a: number): Db;
export function mixed(a: any): any {}
export function generic<T>(value: T): T {
  return value;
}
export function untyped() {
  return null as any;
}
"#;

const FAR: &str = r#"export class Far {
  send(): void {}
}
"#;

/// A class with methods of the same names, so that a name alone says nothing.
const OTHER: &str = r#"export class Other {
  only(): void {}
  rank(): void {}
  near(): void {}
  send(): void {}
  cursor(): void {}
  me(): void {}
}
"#;

const APP: &str = r#"import * as lib from './lib';
import { Db, Search, Sub, arrow, far, generic, later, make, mixed, over, port, untyped } from './lib';
import { Query } from 'outside';

export function variable() {
  const s = make();
  s.only();
}
export function inline() {
  make().only();
}
export function assigned(held: any) {
  (held = make()).only();
}
export function arrowed() {
  arrow().rank();
}
export function row() {
  make().rank().rank().only();
}
export function namespaced() {
  lib.make().only();
}
export function constructed() {
  new Db().cursor().only();
}
export function parameter(db: Db) {
  const s = db.cursor();
  s.rank();
}
export function statics() {
  Db.create().cursor().only();
}
export function inherited() {
  const s = new Sub();
  s.rank().near();
}
export async function awaited() {
  const s = await later();
  s.only();
  (await make()).rank();
}
export async function arrowField() {
  const s = await new Db().open();
  s.only();
}
export async function notAwaited() {
  later().only();
  const s = later();
  s.rank();
}
export function interfaces() {
  port().send();
}
export function imported() {
  far().send();
}
export function overloads() {
  over('a').only();
}
export function unsure() {
  mixed('a').only();
  generic(new Search()).only();
  untyped().only();
  const s = untyped();
  s.rank();
}
export function foreign() {
  new Query().only();
  new Query().rank().only();
  (new Query() as any).only();
  let held: any;
  (held = new Query()).only();
  (new Query() satisfies object).only();
}
export function shadowed(make: any) {
  make().only();
  const s = make();
  s.rank();
}
export class Service {
  db: Db = new Db();
  me(): this {
    return this;
  }
  field() {
    this.db.cursor().only();
  }
  own() {
    this.me().me();
  }
}
// A name that is assigned anywhere in the file is followed only by its written
// type, so these have names of their own.
export function declared() {
  let a: Search;
  a = make();
  a.only();
}
export function nullable() {
  let b: Search | null = null;
  b = make();
  b!.only();
  b?.rank();
}
export function optional() {
  let c: Search | undefined;
  c?.only();
}
export function based(other: any) {
  let d: Search = new Sub();
  d = other;
  d.only();
}
"#;

const LINKS: [&str; 29] = [
    "Service.field -> src/lib.ts:Db.cursor",
    "Service.field -> src/lib.ts:Search.only",
    "Service.own -> src/app.ts:Service.me",
    "arrowField -> src/lib.ts:Search.only",
    "arrowed -> src/lib.ts:Search.rank",
    "assigned -> src/lib.ts:Search.only",
    "awaited -> src/lib.ts:Search.only",
    "awaited -> src/lib.ts:Search.rank",
    "based -> src/lib.ts:Search.only",
    "constructed -> src/lib.ts:Db.cursor",
    "constructed -> src/lib.ts:Search.only",
    "declared -> src/lib.ts:Search.only",
    "imported -> src/far.ts:Far.send",
    "inherited -> src/lib.ts:Search.rank",
    "inherited -> src/lib.ts:Sub.near",
    "inline -> src/lib.ts:Search.only",
    "interfaces -> src/lib.ts:Port.send",
    "namespaced -> src/lib.ts:Search.only",
    "nullable -> src/lib.ts:Search.only",
    "nullable -> src/lib.ts:Search.rank",
    "optional -> src/lib.ts:Search.only",
    "overloads -> src/lib.ts:Search.only",
    "parameter -> src/lib.ts:Db.cursor",
    "parameter -> src/lib.ts:Search.rank",
    "row -> src/lib.ts:Search.only",
    "row -> src/lib.ts:Search.rank",
    "statics -> src/lib.ts:Db.cursor",
    "statics -> src/lib.ts:Search.only",
    "variable -> src/lib.ts:Search.only",
];

fn files() -> Vec<(&'static str, &'static str)> {
    vec![
        ("src/lib.ts", LIB),
        ("src/far.ts", FAR),
        ("src/other.ts", OTHER),
        ("src/app.ts", APP),
    ]
}

/// No class of another file has a name of these, so only here did the guess
/// link a call on a call or a construction.
fn without_other() -> Vec<(&'static str, &'static str)> {
    let mut files = files();
    files.retain(|(path, _)| *path != "src/other.ts");
    files
}

#[test]
#[allow(non_snake_case)]
fn a_call_goes_by_the_written_type__slow() {
    let (_tmp, root) = indexed(&files());
    assert_eq!(links(&root), LINKS);
    ledgerful(&root, &["index", "--incremental"]);
    assert_eq!(links(&root), LINKS);
}

#[test]
#[allow(non_snake_case)]
fn a_call_on_a_call_without_a_class_is_not_linked_to_the_only_method__slow() {
    let (_tmp, root) = indexed(&without_other());
    assert_eq!(links(&root), LINKS);
}

#[test]
#[allow(non_snake_case)]
fn an_index_of_the_release_before_equals_a_fresh_one__slow() {
    let (_tmp, root) = indexed(&without_other());
    let fresh = links(&root);
    // What the release before stored: no rows of return types, and the link by
    // the name.
    let conn = database(&root);
    let changed = conn
        .execute(
            "UPDATE structural_edges SET resolution_status = 'RESOLVED', unresolved_callee = NULL, \
             callee_symbol_id = (SELECT id FROM project_symbols \
             WHERE qualified_name = 'Search.only'), \
             callee_file_id = (SELECT file_id FROM project_symbols \
             WHERE qualified_name = 'Search.only') \
             WHERE evidence = 'method_call:untyped().only()'",
            [],
        )
        .unwrap();
    assert_eq!(changed, 1);
    conn.execute_batch(
        "DELETE FROM file_bindings WHERE bound_name LIKE '#ret:%'; \
         UPDATE index_metadata SET value = '28' WHERE key = 'script_facts'; \
         UPDATE index_metadata SET value = '46' WHERE key = 'call_graph_built';",
    )
    .unwrap();
    drop(conn);
    assert_ne!(links(&root), fresh);
    ledgerful(&root, &["index", "--incremental"]);
    assert_eq!(links(&root), fresh);
}

/// A method whose only caller was the guess stays unknown, not unused (0818).
#[test]
#[allow(non_snake_case)]
fn a_method_that_only_the_guess_linked_is_not_unused__slow() {
    let (_tmp, root) = indexed(&[
        (
            "src/index.ts",
            "import './own';\nexport function main() { helper(); }\nfunction helper() {}\n",
        ),
        (
            "src/own.ts",
            "class Own { reached() {} never() {} }\n\
             function run(x: any) { x.a().reached(); }\n\
             run(new Own());\n",
        ),
    ]);
    let text = ledgerful(&root, &["dead-code", "--json", "--threshold", "0"]);
    let report: serde_json::Value = serde_json::from_str(text.trim()).unwrap();
    let mut unreachable: Vec<&str> = report["findings"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|finding| {
            finding["factors"]
                .as_array()
                .is_some_and(|all| all.iter().any(|one| one == "unreachableFromEntrypoints"))
        })
        .filter_map(|finding| finding["symbolName"].as_str())
        .collect();
    unreachable.sort_unstable();
    assert_eq!(unreachable, ["never"]);
}
