//! 0911: a call on an object that another module makes goes to the method of
//! its class, and to no other method of the name.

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

/// `caller -> callee` of every link to a method from a file that imports the
/// object, whose callers are named `a..`.
fn links(root: &Path) -> Vec<String> {
    let conn = database(root);
    let mut statement = conn
        .prepare(
            "SELECT DISTINCT s.qualified_name || ' -> ' || c.qualified_name \
             FROM structural_edges e \
             JOIN project_symbols s ON s.id = e.caller_symbol_id \
             JOIN project_symbols c ON c.id = e.callee_symbol_id \
             WHERE c.symbol_name IN ('info', 'q', 'go', 'send') \
             AND (s.qualified_name GLOB 'a[0-9]*' OR s.qualified_name GLOB 'n[0-9]*')",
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

const LOG_PY: &str = r#"
class Logger:
    def info(self, x): pass

class Other:
    def info(self, x): pass

def get() -> Logger:
    return Logger()

def make():
    return Logger()

logger = Logger()
typed: Logger = make()
held = get()
twice = Logger()
twice = Other()
if get():
    branched = Logger()
try:
    tried = Logger()
except Exception:
    tried = None
later = None
def setup():
    global later
    later = Logger()
later = Logger()
gone = Logger()
del gone
patched = Logger()
patched.info = print
outside = dict()
"#;

const APP_PY: &str = r#"
from pk.log import logger, typed, held, twice, branched, tried, later, gone, patched, outside
from pk.log import logger as renamed
from pk import shared
from pk import log
import pk.log

def a1(): logger.info(1)
def a2(): typed.info(1)
def a3(): held.info(1)
def a4(): log.logger.info(1)
def a5(): pk.log.logger.info(1)
def a6(): renamed.info(1)
def a7(): shared.info(1)
def n01(): twice.info(1)
def n02(): branched.info(1)
def n03(): tried.info(1)
def n04(): later.info(1)
def n05(): gone.info(1)
def n06(): patched.info(1)
def n07(): outside.info(1)
def n08(logger): logger.info(1)
def n09():
    logger = dict()
    logger.info(1)
def n10():
    x = logger()
    x.info(1)
def n11(x: logger): x.info(1)
"#;

/// The file gives the name in the module another value.
const SET_PY: &str = r#"
from pk import log

log.logger = None

def n12(): log.logger.info(1)
"#;

/// The file gives the object the method by `setattr`.
const ATTR_PY: &str = r#"
from pk import log
from pk.log import logger, typed, held

setattr(logger, "info", print)
setattr(typed, "other", print)
setattr(held, input(), print)
setattr(log, "logger", None)
setattr(log.typed, "info", print)

def n13(): logger.info(1)
def a8(): typed.info(1)
def n14(): held.info(1)
def n15(): log.logger.info(1)
def n16(): log.typed.info(1)
def a9(): log.held.info(1)
"#;

const PYTHON: &[&str] = &[
    "a1 -> Logger.info",
    "a2 -> Logger.info",
    "a3 -> Logger.info",
    "a4 -> Logger.info",
    "a5 -> Logger.info",
    "a6 -> Logger.info",
    "a7 -> Logger.info",
    "a8 -> Logger.info",
    "a9 -> Logger.info",
];

fn python() -> Vec<(&'static str, &'static str)> {
    vec![
        ("pk/__init__.py", "from .log import logger as shared\n"),
        ("pk/log.py", LOG_PY),
        ("app.py", APP_PY),
        ("set.py", SET_PY),
        ("attr.py", ATTR_PY),
    ]
}

const LIB_TS: &str = r#"
export class Logger {
  info(x: string) {}
}
export class Other {
  info(x: string) {}
  send() {}
}
export interface Port {
  send(): void;
}
export function make(): Logger {
  return new Logger();
}
export const logger = new Logger();
export const typed: Logger = build();
export const held = make();
export const port: Port = build();
export default new Logger();
const local = new Logger();
export { local as renamed };
export let again = new Logger();
again = new Other();
export let late;
export function setup() {
  late = new Logger();
}
export const patched = new Logger();
function noop() {}
patched.info = noop;
export const assigned = new Logger();
Object.assign(assigned, { info: noop });
export const mixed = new Logger();
Object.assign(mixed, late);
export const other = new Logger();
Object.assign(other, { send: noop });
export const caller = new Logger();
export const member = new Logger();
"#;

const APP_TS: &str = r#"
import dflt, { logger, typed, held, port, renamed, again, late, patched } from './lib';
import { assigned, mixed, other, caller } from './lib';
import * as all from './lib';
import { shared } from './barrel';

export function a1() { logger.info('a'); }
export function a2() { typed.info('a'); }
export function a3() { held.info('a'); }
export function a4() { all.logger.info('a'); }
export function a5() { dflt.info('a'); }
export function a6() { renamed.info('a'); }
export function a7() { shared.info('a'); }
export function a8() { port.send(); }
export function a9() { other.info('a'); }
export function n1() { again.info('a'); }
export function n2() { late.info('a'); }
export function n3() { patched.info('a'); }
export function n4(logger: any) { logger.info('a'); }
export function n5() { logger().info('a'); }
export function n6() { const x = new logger(); x.info('a'); }
export function n7() { assigned.info('a'); }
export function n8() { mixed.info('a'); }
Object.defineProperty(caller, 'info', {});
all.member.info = dflt.info;
Object.assign(other, { send() {} });
export function n9() { caller.info('a'); all.member.info('a'); }
"#;

const TYPESCRIPT: &[&str] = &[
    "a1 -> Logger.info",
    "a2 -> Logger.info",
    "a3 -> Logger.info",
    "a4 -> Logger.info",
    "a5 -> Logger.info",
    "a6 -> Logger.info",
    "a7 -> Logger.info",
    "a8 -> Port.send",
    "a9 -> Logger.info",
];

fn typescript() -> Vec<(&'static str, &'static str)> {
    vec![
        ("src/lib.ts", LIB_TS),
        (
            "src/barrel.ts",
            "export { logger as shared } from './lib';\n",
        ),
        ("src/app.ts", APP_TS),
    ]
}

const KIT_JS: &str = r#"
class Kit { go() {} }
class Oth { go() {} }
const kit = new Kit();
module.exports = { kit, made: new Oth(), Kit };
"#;

const DB_MJS: &str = r#"
export class Db { q() {} }
export class D2 { q() {} }
export const db = new Db();
"#;

const USE_JS: &str = r#"
const { kit, made } = require('./kit');
const k = require('./kit');
const ex = require('./ex');
function a1() { kit.go(); }
function a2() { k.kit.go(); }
function a3() { made.go(); }
function a4() { ex.box.go(); }
function n1(kit) { kit.go(); }
"#;

const EX_JS: &str = r#"
const { Kit } = require('./kit');
exports.box = new Kit();
"#;

const JAVASCRIPT: &[&str] = &[
    "a1 -> Db.q",
    "a1 -> Kit.go",
    "a2 -> Kit.go",
    "a3 -> Oth.go",
    "a4 -> Kit.go",
];

fn javascript() -> Vec<(&'static str, &'static str)> {
    vec![
        ("kit.js", KIT_JS),
        ("ex.js", EX_JS),
        ("use.js", USE_JS),
        ("db.mjs", DB_MJS),
        (
            "um.mjs",
            "import { db } from './db.mjs';\nexport function a1() { db.q(); }\n",
        ),
    ]
}

#[test]
#[allow(non_snake_case)]
fn an_imported_object_of_python_has_the_methods_of_its_class__slow() {
    let (_tmp, root) = indexed(&python());
    assert_eq!(links(&root), PYTHON);
}

#[test]
#[allow(non_snake_case)]
fn an_imported_object_of_typescript_has_the_methods_of_its_class__slow() {
    let (_tmp, root) = indexed(&typescript());
    assert_eq!(links(&root), TYPESCRIPT);
}

#[test]
#[allow(non_snake_case)]
fn an_imported_object_of_javascript_has_the_methods_of_its_class__slow() {
    let (_tmp, root) = indexed(&javascript());
    assert_eq!(links(&root), JAVASCRIPT);
}

#[test]
#[allow(non_snake_case)]
fn another_class_in_the_module_renews_the_links_of_its_importers__slow() {
    let log = LOG_PY.replace("logger = Logger()", "logger = Other()");
    let lib = LIB_TS.replace("const logger = new Logger()", "const logger = new Other()");
    let mut files = python();
    files.extend(typescript());
    let (_tmp, root) = indexed(&files);
    write(&root, "pk/log.py", &log);
    write(&root, "src/lib.ts", &lib);
    ledgerful(&root, &["index", "--incremental"]);
    let after = links(&root);
    // The callers of Python and of TypeScript have the same names.
    assert!(after.contains(&"a1 -> Other.info".to_string()), "{after:?}");
    assert!(after.contains(&"a4 -> Other.info".to_string()), "{after:?}");
    for (path, content) in &mut files {
        match *path {
            "pk/log.py" => *content = log.as_str(),
            "src/lib.ts" => *content = lib.as_str(),
            _ => {}
        }
    }
    let (_fresh_tmp, fresh) = indexed(&files);
    assert_eq!(after, links(&fresh));
}

#[test]
#[allow(non_snake_case)]
fn an_index_of_the_release_before_equals_a_fresh_one__slow() {
    let (_tmp, root) = indexed(&python());
    let fresh = links(&root);
    // What the release before stored: no rows of objects and no link.
    let conn = database(&root);
    conn.execute_batch(
        "UPDATE structural_edges SET resolution_status = 'UNRESOLVED', \
         unresolved_callee = 'logger.info', callee_symbol_id = NULL, callee_file_id = NULL \
         WHERE evidence = 'method_call:logger.info(1)'; \
         DELETE FROM file_bindings WHERE bound_name LIKE '#val:%'; \
         UPDATE index_metadata SET value = '29' WHERE key = 'script_facts'; \
         UPDATE index_metadata SET value = '47' WHERE key = 'call_graph_built';",
    )
    .unwrap();
    drop(conn);
    assert_ne!(links(&root), fresh);
    ledgerful(&root, &["index", "--incremental"]);
    assert_eq!(links(&root), fresh);
}
