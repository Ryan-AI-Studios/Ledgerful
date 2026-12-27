//! 0801: a name that a function binds itself is not the function of the module
//! that has the same name, and a function inside another one is seen from there
//! only. Each shape is called and handed over.

use crate::common::{git_add_and_commit, nested_repo_root, run_cli_isolated, setup_git_repo};
use std::fs;
use tempfile::tempdir;

/// The names of the functions whose links are read.
const NAMES: &str = "('load','help','deep','d1','boot','inner','setup','check','blk','shown')";

/// A repository of `files`, indexed: `file:caller -> file:line` of each link of
/// a function of [`NAMES`], and `file uses file:line` for code outside any.
fn links(files: &[(&str, &str)]) -> Vec<String> {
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
    let mut statement = conn
        .prepare(&format!(
            "SELECT f.file_path || ':' || s.symbol_name || ' -> ' || g.file_path || ':' \
                    || c.line_start \
             FROM structural_edges e \
             JOIN project_symbols s ON s.id = e.caller_symbol_id \
             JOIN project_files f ON f.id = e.caller_file_id \
             JOIN project_symbols c ON c.id = e.callee_symbol_id \
             JOIN project_files g ON g.id = c.file_id \
             WHERE c.symbol_name IN {NAMES} \
             UNION \
             SELECT f.file_path || ' uses ' || g.file_path || ':' || c.line_start \
             FROM file_uses u \
             JOIN project_files f ON f.id = u.file_id \
             JOIN project_symbols c ON c.id = u.callee_symbol_id \
             JOIN project_files g ON g.id = c.file_id \
             WHERE c.symbol_name IN {NAMES} \
             ORDER BY 1"
        ))
        .unwrap();
    statement
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

#[test]
#[allow(non_snake_case)]
fn a_name_of_a_python_function_is_its_own__slow() {
    let files = [
        (
            "lib.py",
            r##"def load():
    pass
def deep():
    pass
"##,
        ),
        (
            "case_name.py",
            r##"def load(x=None):
    return x


def called(e, v):
    match e:
        case load:
            pass
    load()


def named(e, v):
    match e:
        case load:
            pass
    map(load, v)
"##,
        ),
        (
            "case_keyword_value.py",
            r##"def load(x=None):
    return x


def called(e, v):
    match e:
        case Point(a=load):
            pass
    load()


def named(e, v):
    match e:
        case Point(a=load):
            pass
    map(load, v)
"##,
        ),
        (
            "case_position.py",
            r##"def load(x=None):
    return x


def called(e, v):
    match e:
        case Point(load):
            pass
    load()


def named(e, v):
    match e:
        case Point(load):
            pass
    map(load, v)
"##,
        ),
        (
            "case_star.py",
            r##"def load(x=None):
    return x


def called(e, v):
    match e:
        case [*load]:
            pass
    load()


def named(e, v):
    match e:
        case [*load]:
            pass
    map(load, v)
"##,
        ),
        (
            "case_double_star.py",
            r##"def load(x=None):
    return x


def called(e, v):
    match e:
        case {**load}:
            pass
    load()


def named(e, v):
    match e:
        case {**load}:
            pass
    map(load, v)
"##,
        ),
        (
            "case_as.py",
            r##"def load(x=None):
    return x


def called(e, v):
    match e:
        case 1 as load:
            pass
    load()


def named(e, v):
    match e:
        case 1 as load:
            pass
    map(load, v)
"##,
        ),
        (
            "case_or.py",
            r##"def load(x=None):
    return x


def called(e, v):
    match e:
        case (1, load) | [load]:
            pass
    load()


def named(e, v):
    match e:
        case (1, load) | [load]:
            pass
    map(load, v)
"##,
        ),
        (
            "case_dotted.py",
            r##"def load(x=None):
    return x


def called(e, v):
    match e:
        case load.X:
            pass
    load()


def named(e, v):
    match e:
        case load.X:
            pass
    map(load, v)
"##,
        ),
        (
            "case_class.py",
            r##"def load(x=None):
    return x


def called(e, v):
    match e:
        case load(a=1):
            pass
    load()


def named(e, v):
    match e:
        case load(a=1):
            pass
    map(load, v)
"##,
        ),
        (
            "case_keyword_name.py",
            r##"def load(x=None):
    return x


def called(e, v):
    match e:
        case Point(load=1):
            pass
    load()


def named(e, v):
    match e:
        case Point(load=1):
            pass
    map(load, v)
"##,
        ),
        (
            "import_module.py",
            r##"def load(x=None):
    return x


def called(e, v):
    import load
    load()


def named(e, v):
    import load
    map(load, v)
"##,
        ),
        (
            "import_as.py",
            r##"def load(x=None):
    return x


def called(e, v):
    import z as load
    load()


def named(e, v):
    import z as load
    map(load, v)
"##,
        ),
        (
            "from_missing.py",
            r##"def load(x=None):
    return x


def called(e, v):
    from z import y as load
    load()


def named(e, v):
    from z import y as load
    map(load, v)
"##,
        ),
        (
            "from_lib.py",
            r##"def load(x=None):
    return x


def called(e, v):
    from lib import load
    load()


def named(e, v):
    from lib import load
    map(load, v)
"##,
        ),
        (
            "from_outer.py",
            r##"def load():
    pass


def outer():
    from lib import load

    def inner():
        load()

    return inner


def other():
    load()
"##,
        ),
        (
            "from_only.py",
            r##"def called():
    from lib import load
    load()
"##,
        ),
        (
            "nested.py",
            r##"def one(v):
    def deep():
        pass

    def sib():
        deep()

    def named():
        map(deep, v)

    f = lambda: deep()

    def dec(g):
        def wrapper():
            deep()
            return g

        return wrapper

    class K:
        def m(self):
            deep()

    return sib


def two(v):
    deep()


def three(v):
    map(deep, v)


deep()
x = deep
"##,
        ),
        (
            "nested_import.py",
            r##"from lib import deep

def one():
    def deep():
        pass
    deep()

def two():
    deep()

def three(v):
    map(deep, v)
"##,
        ),
        (
            "nested_global.py",
            r##"def setup():
    global deep

    def deep():
        pass


def run():
    deep()
"##,
        ),
        (
            "top_with.py",
            r##"from lib import load
with open("x") as load:
    print(load)
    load()
print(load)
"##,
        ),
        (
            "top_except.py",
            r##"from lib import load
try:
    pass
except OSError as load:
    print(load)
    load()
"##,
        ),
        (
            "top_assign.py",
            r##"from lib import load
load = make()
print(load)
load()
"##,
        ),
        (
            "top_for.py",
            r##"from lib import load
for load in []:
    pass
print(load)
load()
"##,
        ),
        (
            "top_before.py",
            r##"from lib import load
print(load)
load = make()
"##,
        ),
        (
            "top_wrap.py",
            r##"from lib import load
load = wrap(load)
load()
"##,
        ),
        (
            "top_again.py",
            r##"from lib import load
load = None
from lib import load
load()
"##,
        ),
        (
            "top_except_after.py",
            r##"from lib import load
try:
    pass
except OSError as load:
    pass
print(load)
"##,
        ),
        (
            "top_maybe.py",
            r##"from lib import load
if x:
    load = None
load()
"##,
        ),
    ];
    let expected = [
        "case_class.py:called -> case_class.py:1",
        "case_class.py:named -> case_class.py:1",
        "case_dotted.py:called -> case_dotted.py:1",
        "case_dotted.py:named -> case_dotted.py:1",
        "case_keyword_name.py:called -> case_keyword_name.py:1",
        "case_keyword_name.py:named -> case_keyword_name.py:1",
        "from_lib.py:called -> lib.py:1",
        "from_lib.py:named -> lib.py:1",
        "from_only.py:called -> lib.py:1",
        "from_outer.py:inner -> lib.py:1",
        "from_outer.py:other -> from_outer.py:1",
        "from_outer.py:outer -> from_outer.py:8",
        "nested.py:m -> nested.py:2",
        "nested.py:named -> nested.py:2",
        "nested.py:one -> nested.py:2",
        "nested.py:sib -> nested.py:2",
        "nested.py:wrapper -> nested.py:2",
        "nested_global.py:run -> nested_global.py:4",
        "nested_import.py:one -> nested_import.py:4",
        "nested_import.py:three -> lib.py:3",
        "nested_import.py:two -> lib.py:3",
        "top_again.py uses lib.py:1",
        "top_before.py uses lib.py:1",
        "top_except_after.py uses lib.py:1",
        "top_maybe.py uses lib.py:1",
        "top_wrap.py uses lib.py:1",
    ];
    assert_eq!(links(&files), expected);
}

#[test]
#[allow(non_snake_case)]
fn a_name_of_a_script_function_is_its_own__slow() {
    let files = [
        (
            "o.ts",
            r##"export function deep() {}
export function d1() { return 1; }
"##,
        ),
        (
            "for_of_var.ts",
            r##"function help(x?: any) { return x; }
export function called(i: any, v: any[]) {
  for (var help of i) {}
  help();
}
export function named(i: any, v: any[]) {
  for (var help of i) {}
  v.map(help);
}
"##,
        ),
        (
            "for_in_var.ts",
            r##"function help(x?: any) { return x; }
export function called(i: any, v: any[]) {
  if (i) { for (var help in i) {} }
  help();
}
export function named(i: any, v: any[]) {
  if (i) { for (var help in i) {} }
  v.map(help);
}
"##,
        ),
        (
            "for_of_let.ts",
            r##"function help(x?: any) { return x; }
export function called(i: any, v: any[]) {
  for (let help of i) {}
  help();
}
export function named(i: any, v: any[]) {
  for (let help of i) {}
  v.map(help);
}
"##,
        ),
        (
            "local_class.ts",
            r##"function help(x?: any) { return x; }
export function called(i: any, v: any[]) {
  class help {}
  help();
}
export function named(i: any, v: any[]) {
  class help {}
  v.map(help);
}
"##,
        ),
        (
            "local_enum.ts",
            r##"function help(x?: any) { return x; }
export function called(i: any, v: any[]) {
  enum help { A }
  help();
}
export function named(i: any, v: any[]) {
  enum help { A }
  v.map(help);
}
"##,
        ),
        (
            "local_namespace.ts",
            r##"function help(x?: any) { return x; }
export function called(i: any, v: any[]) {
  namespace help { export const a = 1; }
  help();
}
export function named(i: any, v: any[]) {
  namespace help { export const a = 1; }
  v.map(help);
}
"##,
        ),
        (
            "block_class.ts",
            r##"function help(x?: any) { return x; }
export function called(i: any, v: any[]) {
  { class help {} }
  help();
}
export function named(i: any, v: any[]) {
  { class help {} }
  v.map(help);
}
"##,
        ),
        (
            "expression_outside.ts",
            r##"function help(x?: any) { return x; }
export function called(i: any, v: any[]) {
  const f = function help() {};
  help();
}
export function named(i: any, v: any[]) {
  const f = function help() {};
  v.map(help);
}
"##,
        ),
        (
            "expression_name.ts",
            r##"function help() {}
export function called(v: any[]) {
  return function help() { help(); };
}
export function named(v: any[]) {
  return function help() { v.map(help); };
}
export function inClass(v: any[]) {
  return class help { m() { help(); v.map(help); } };
}
"##,
        ),
        (
            "nested.ts",
            r##"export function one(v: any[]) {
  function deep() {}
  function sib() { deep(); }
  function named() { v.map(deep); }
  const cl = () => deep();
  v.forEach(function () { deep(); });
  class K { m() { deep(); } }
  return [sib, named, cl, K];
}
export function two(v: any[]) { deep(); }
export function three(v: any[]) { v.map(deep); }
deep();
export const x = deep;
"##,
        ),
        (
            "nested_import.ts",
            r##"import { deep } from './o';
export function one() {
  function deep() {}
  deep();
}
export function two() { deep(); }
export function three(v: any[]) { v.map(deep); }
"##,
        ),
        (
            "anonymous.ts",
            r##"export default function () {
  function inner() {}
  inner();
}
export function other() { inner(); }
"##,
        ),
        (
            "suite.test.ts",
            r##"describe('x', () => {
  const setup = () => 1;
  function check() { setup(); }
  it('a', () => { check(); });
});
function outside(v: any[]) { setup(); v.map(check); }
"##,
        ),
        (
            "d1.test.ts",
            r##"import { d1 } from './o';
test('a', () => { const d1 = () => 9; d1(); });
test('b', () => { d1(); });
"##,
        ),
        (
            "page.js",
            r##"function init() {
  function boot() {}
  window.boot = boot;
}
function later() {
  boot();
}
"##,
        ),
        (
            "page2.js",
            r##"(function () {
  function boot() {}
  function shown() {}
  Object.assign(window, /* all */ { boot, shown: shown });
})();
function later() {
  boot();
  shown();
}
"##,
        ),
    ];
    let expected = [
        // The default export is a function, so `inner` has a caller (0802).
        "anonymous.ts:default -> anonymous.ts:2",
        "block_class.ts:called -> block_class.ts:1",
        "block_class.ts:named -> block_class.ts:1",
        "d1.test.ts uses o.ts:2",
        "expression_outside.ts:called -> expression_outside.ts:1",
        "expression_outside.ts:named -> expression_outside.ts:1",
        "for_of_let.ts:called -> for_of_let.ts:1",
        "for_of_let.ts:named -> for_of_let.ts:1",
        "nested.ts:cl -> nested.ts:2",
        "nested.ts:m -> nested.ts:2",
        "nested.ts:named -> nested.ts:2",
        "nested.ts:one -> nested.ts:2",
        "nested.ts:sib -> nested.ts:2",
        "nested_import.ts:one -> nested_import.ts:3",
        "nested_import.ts:three -> o.ts:1",
        "nested_import.ts:two -> o.ts:1",
        "page.js:init -> page.js:2",
        "page.js:later -> page.js:2",
        "page2.js:later -> page2.js:2",
        "page2.js:later -> page2.js:3",
        "suite.test.ts:check -> suite.test.ts:2",
    ];
    assert_eq!(links(&files), expected);
}

#[test]
#[allow(non_snake_case)]
fn a_rust_function_inside_a_function_is_seen_there_only__slow() {
    let files = [
        (
            "Cargo.toml",
            r##"[package]
name = "x"
version = "0.1.0"
edition = "2021"
"##,
        ),
        (
            "src/lib.rs",
            r##"mod block;
mod globbed;
mod imported;
mod nested;
mod o;
"##,
        ),
        (
            "src/o.rs",
            r##"pub fn deep() {}
"##,
        ),
        (
            "src/nested.rs",
            r##"pub fn one(v: Vec<u8>) {
    fn deep() {}
    fn sib() { deep(); }
    fn named(v: Vec<u8>) { v.into_iter().for_each(deep); }
    let c = || deep();
    struct K;
    impl K { fn m() { deep(); } }
}
pub fn two() { deep(); }
pub fn three(v: Vec<u8>) { v.into_iter().for_each(deep); }
pub static DEEP: fn() = deep;
"##,
        ),
        (
            "src/imported.rs",
            r##"use crate::o::deep;
pub fn one() {
    fn deep() {}
    deep();
}
pub fn two() { deep(); }
pub fn three(v: Vec<u8>) { v.into_iter().for_each(deep); }
"##,
        ),
        (
            "src/globbed.rs",
            r##"use crate::o::*;
pub fn one() {
    fn deep() {}
    deep();
}
pub fn two() { deep(); }
pub fn three(v: Vec<u8>) { v.into_iter().for_each(deep); }
"##,
        ),
        (
            "src/block.rs",
            r##"pub fn four() {
    {
        fn blk() {}
        blk();
    }
    blk();
}
"##,
        ),
    ];
    let expected = [
        "src/block.rs:four -> src/block.rs:3",
        "src/globbed.rs:one -> src/globbed.rs:3",
        // `three` hands over a name of a glob, which is never linked (0797).
        "src/globbed.rs:two -> src/o.rs:1",
        "src/imported.rs:one -> src/imported.rs:3",
        "src/imported.rs:three -> src/o.rs:1",
        "src/imported.rs:two -> src/o.rs:1",
        "src/nested.rs:m -> src/nested.rs:2",
        "src/nested.rs:named -> src/nested.rs:2",
        "src/nested.rs:one -> src/nested.rs:2",
        "src/nested.rs:sib -> src/nested.rs:2",
    ];
    assert_eq!(links(&files), expected);
}

/// A function inside another one that the outer one hands out under its name.
#[test]
#[allow(non_snake_case)]
fn a_function_that_its_holder_hands_out_is_seen_outside__slow() {
    let files = [
        (
            "made.py",
            r##"def _make():
    def help():
        pass
    def deep():
        pass
    return help, deep
help, deep = _make()
def run():
    help()
    deep()
"##,
        ),
        (
            "other.py",
            r##"def _make():
    def help():
        pass
help = unknown()
def run():
    help()
"##,
        ),
        (
            "wrapped.js",
            r##"var help = /** @class */ (function () {
  function help() {}
  return help;
}());
export function run() { help(); return new help(); }
"##,
        ),
        (
            "apart.js",
            r##"var other = (function () {
  function help() {}
  return help;
}());
export function run() { help(); }
"##,
        ),
        (
            "arrow.ts",
            r##"export const createStore = () => {
  const help = (a: number) => a;
  return { help };
};
const { help } = createStore();
export function run() { help(1); }
"##,
        ),
        (
            "waited.ts",
            r##"const load2 = async () => {
  function help() {}
  function deep() {}
  return { help, deep };
};
const { help } = (await load2()) as Api;
const { deep } = window.kept || (await load2());
export function run() { help(); deep(); }
"##,
        ),
        (
            "typed.ts",
            r##"const load3 = (async <T,>() => {
  function help() {}
  function deep() {}
  return { help, deep };
}) as Factory;
const { help = none } = await load3<Foo>();
const { deep } = window.kept ? load3() : none;
export function run() { help(); deep(); }
"##,
        ),
        (
            "unlike.js",
            r##"const make = () => {
  const help = () => 1;
  return help;
};
const help = makeOther(make());
export function run() { help(); }
"##,
        ),
        (
            "asked.js",
            r##"function check() {
  function help() {}
  return Boolean(help);
}
const { help } = check() ? other() : other2(check() === 1);
export function run() { help(); }
"##,
        ),
        (
            "inside.js",
            r##"export function outer() {
  const { help } = build();
  function build() {
    function help() {}
    return { help };
  }
  function run() { return [1].map(run2); }
  function run2() { help(); }
}
export function far() { help(); }
"##,
        ),
    ];
    let expected = [
        "arrow.ts:createStore -> arrow.ts:2",
        "arrow.ts:run -> arrow.ts:2",
        "asked.js uses asked.js:1",
        "asked.js:check -> asked.js:2",
        "inside.js:build -> inside.js:4",
        "made.py:_make -> made.py:2",
        "made.py:_make -> made.py:4",
        "made.py:run -> made.py:2",
        "made.py:run -> made.py:4",
        "typed.ts:load3 -> typed.ts:2",
        "typed.ts:load3 -> typed.ts:3",
        "typed.ts:run -> typed.ts:2",
        "typed.ts:run -> typed.ts:3",
        "unlike.js:make -> unlike.js:2",
        "waited.ts:load2 -> waited.ts:2",
        "waited.ts:load2 -> waited.ts:3",
        "waited.ts:run -> waited.ts:2",
        "waited.ts:run -> waited.ts:3",
        "wrapped.js:run -> wrapped.js:2",
    ];
    assert_eq!(links(&files), expected);
}
