//! 0912: the written type of a field of TypeScript says the class of what the
//! field holds, so a call behind it goes to the method of that class, and to no
//! other method of the name.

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

/// `caller -> callee` of every link from a function named `a..` or `n..` to a
/// method of the two classes.
fn links(root: &Path) -> Vec<String> {
    let conn = database(root);
    let mut statement = conn
        .prepare(
            "SELECT DISTINCT s.symbol_name || ' -> ' || c.qualified_name \
             FROM structural_edges e \
             JOIN project_symbols s ON s.id = e.caller_symbol_id \
             JOIN project_symbols c ON c.id = e.callee_symbol_id \
             WHERE c.symbol_name IN ('child', 'typed', 'key') \
             AND (s.symbol_name GLOB 'a[0-9]*' OR s.symbol_name GLOB 'n[0-9]*')",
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

/// Both classes have each method name.
const LOC: &str = r#"
export class Location {
    child() {}
    typed(): Location { return this; }
    key() {}
}
export class Other {
    child() {}
    typed(): Other { return this; }
    key() {}
}
"#;

const TYPES: &str = r#"
import { Location, Other } from './loc';
export interface Ctx {
    location: Location;
    nested: { location: Location };
    maybe?: Location | null;
}
export type Ctx2 = { location: Location };
export class Holder {
    location: Location;
    constructor(private readonly log: Location) {}
}
export interface Base { base: Location }
export interface Sub extends Base { own: Location }
export class Upper { upper: Location; }
export class Lower extends Upper {}
export class Loose extends Upper { upper: any; }
export default interface Main { main: Location }
interface Kept { kept: Location }
export { Kept as Shown };
export interface Outer { ctx: Ctx; alias: Ctx2; holder: Holder }
export interface Deep { a: { b: { c: { d: { e: Location } } } }; self: Deep }
export interface Unsure {
    both: Location | Other;
    anything: any;
    call: () => Location;
}
export interface Box<T> { value: T }
export interface Dict { [key: string]: Location }
export interface Merged { merged: Location }
export interface Merged { merged: Other }
"#;

const APP: &str = r#"
import Main, { Ctx, Ctx2, Holder, Sub, Lower, Outer, Deep } from './types';
import type { Shown } from './types';
import { Ctx as Passed } from './barrel';
import { Aliased } from './aliased';

export function a01({ location }: Ctx) { location.child(); }
export function a02({ location: here }: Ctx) { here.child(); }
export function a03(ctx: Ctx) { ctx.location.child(); }
export function a04(ctx: Ctx) { const { location } = ctx; location.child(); }
export function a05(ctx: Ctx) { const l = ctx.location; l.child(); }
export function a06({ location }: Ctx2) { location.child(); }
export function a07(h: Holder) { h.location.child(); }
export function a08(ctx: Ctx) { ctx.nested.location.child(); }
export function a09({ maybe }: Ctx) { maybe?.child(); }
export function a10(ctx: Ctx) { ctx.maybe?.child(); }
export function a11(ctx: Ctx) { ctx.location.typed().key(); }
export function a12({ location }: { location: Location }) { location.child(); }
export const a13 = ({ nested: { location } }: Ctx) => { location.child(); };
export function a14(s: Sub) { s.own.child(); }
export function a15(s: Sub) { s.base.child(); }
export function a16(l: Lower) { l.upper.child(); }
export function a17(m: Main) { m.main.child(); }
export function a18(s: Shown) { s.kept.child(); }
export function a19(o: Outer) { o.ctx.location.child(); }
export function a20(o: Outer) { o.alias.location.child(); }
export function a21(o: Outer) { o.holder.location.child(); }
export function a22(d: Deep) { d.a.b.c.d.e.child(); }
export function a23(p: Passed) { p.location.child(); }
export function a24(x: Aliased) { x.at.child(); }
export class S {
    constructor(private ctx: Ctx) {}
    a25() { this.ctx.location.child(); }
    a26() { const { location } = this.ctx; location.child(); }
}
export function a27({ log }: Holder) { log.child(); }
interface Here { at: Location }
export function a28(h: Here) { h.at.child(); }
import { Location } from './loc';
"#;

/// The declaring file reads its own name `Location`.
const ALIASED: &str = r#"
import { Other as Location } from './loc';
export interface Aliased { at: Location }
"#;

/// `Location` of this file is the one of the browser.
const BARE: &str = "export interface Bare { at: Location }\n";

const NEG: &str = r#"
import { Location, Other } from './loc';
import { Ctx, Loose, Deep, Unsure, Box, Dict, Merged } from './types';
import { Bare } from './bare';
import { Ctx2 } from './shadow';

export function n01(ctx: Partial<Ctx>) { ctx.location.child(); }
export function n02(ctx: Ctx & { more: number }) { ctx.location.child(); }
export function n03(u: Unsure) { u.both.child(); u.anything.child(); u.call.child(); }
export function n04(b: Box<Location>) { b.value.child(); }
export function n05(d: Dict) { d.some.child(); }
export function n06(m: Merged) { m.merged.child(); }
export function n07({ location = other }: Ctx) { location.child(); }
export function n08({ ...location }: Ctx) { location.child(); }
export function n09({ Location }: any) { Location.child(); }
export function n10(l: Loose) { l.upper.child(); }
export function n11(ctx: Ctx) { let { location } = ctx; location = x; location.child(); }
export function n12(d: Deep) { d.self.a.b.c.d.e.child(); }
export function n13<Ctx>(ctx: Ctx) { ctx.location.child(); }
export function n14(b: Bare) { b.at.child(); }
export function n15(c: Ctx2) { c.location.child(); }
export function n16(ctx: any) { ctx.location.child(); }
"#;

/// The file gives the object another method.
const PUT: &str = r#"
import { Ctx } from './types';
export function n17(c: Ctx) { Object.assign(c.location, { child() {} }); c.location.child(); }
export function a29(c: Ctx) { c.maybe!.child(); }
"#;
const PUT_INDEX: &str = r#"
import { Ctx } from './types';
export function n18(c: Ctx) { c.location['child'] = () => {}; c.location.child(); }
"#;
const PUT_NAME: &str = r#"
import { Ctx } from './types';
export function n19({ location }: Ctx) {
    Object.defineProperty(location, 'child', {});
    location.child();
}
export function a30(c: Ctx) { c.location.child(); }
"#;

/// Its own `Ctx2` goes before that of the star.
const SHADOW: &str = r#"
export * from './types';
export interface Ctx2 { none: number }
"#;

fn files() -> Vec<(&'static str, &'static str)> {
    vec![
        ("src/loc.ts", LOC),
        ("src/types.ts", TYPES),
        ("src/barrel.ts", "export * from './types';\n"),
        ("src/shadow.ts", SHADOW),
        ("src/aliased.ts", ALIASED),
        ("src/bare.ts", BARE),
        ("src/app.ts", APP),
        ("src/neg.ts", NEG),
        ("src/put.ts", PUT),
        ("src/put_index.ts", PUT_INDEX),
        ("src/put_name.ts", PUT_NAME),
    ]
}

fn expected() -> Vec<String> {
    let mut all: Vec<String> = (1..=10)
        .chain(12..=23)
        .chain(25..=30)
        .map(|n| format!("a{n:02} -> Location.child"))
        .collect();
    all.extend(
        [
            "a11 -> Location.key",
            "a11 -> Location.typed",
            "a24 -> Other.child",
        ]
        .map(String::from),
    );
    all.sort();
    all
}

#[test]
#[allow(non_snake_case)]
fn a_call_behind_a_typed_field_goes_to_the_method_of_its_class__slow() {
    let (_tmp, root) = indexed(&files());
    assert_eq!(links(&root), expected());
}

#[test]
#[allow(non_snake_case)]
fn another_type_of_a_field_renews_the_links_of_its_users__slow() {
    let types = TYPES.replacen("location: Location;", "location: Other;", 1);
    let mut files = files();
    let (_tmp, root) = indexed(&files);
    write(&root, "src/types.ts", &types);
    ledgerful(&root, &["index", "--incremental"]);
    let after = links(&root);
    assert!(
        after.contains(&"a03 -> Other.child".to_string()),
        "{after:?}"
    );
    for (path, content) in &mut files {
        if *path == "src/types.ts" {
            *content = types.as_str();
        }
    }
    let (_fresh_tmp, fresh) = indexed(&files);
    assert_eq!(after, links(&fresh));
}

#[test]
#[allow(non_snake_case)]
fn an_index_of_the_release_before_equals_a_fresh_one_with_field_types__slow() {
    let (_tmp, root) = indexed(&files());
    let fresh = links(&root);
    // What the release before stored: no rows of fields and no link.
    let conn = database(&root);
    conn.execute_batch(
        "UPDATE structural_edges SET resolution_status = 'UNRESOLVED', \
         unresolved_callee = 'location.child', callee_symbol_id = NULL, callee_file_id = NULL \
         WHERE evidence LIKE 'method_call:%.child()'; \
         DELETE FROM file_bindings WHERE bound_name LIKE '#field%'; \
         UPDATE index_metadata SET value = '30' WHERE key = 'script_facts'; \
         UPDATE index_metadata SET value = '48' WHERE key = 'call_graph_built';",
    )
    .unwrap();
    drop(conn);
    assert_ne!(links(&root), fresh);
    ledgerful(&root, &["index", "--incremental"]);
    assert_eq!(links(&root), fresh);
}
