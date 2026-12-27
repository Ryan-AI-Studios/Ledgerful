//! 0799: a plain call of a name that the file neither declares nor imports is
//! stored without a target.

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
    ledgerful(&root, &["index"]);
    (tmp, root)
}

/// `caller:name -> file of the callee`, or the status of an unlinked call, for
/// plain calls, `new name()` and tags.
fn calls(root: &Path) -> Vec<String> {
    let conn = rusqlite::Connection::open(root.join(".ledgerful").join("state").join("ledger.db"))
        .unwrap();
    let mut statement = conn
        .prepare(
            "SELECT s.symbol_name || ':' || COALESCE(c.symbol_name, e.unresolved_callee) \
                    || ' -> ' || COALESCE(t.file_path, e.resolution_status) \
             FROM structural_edges e \
             JOIN project_symbols s ON s.id = e.caller_symbol_id \
             LEFT JOIN project_symbols c ON c.id = e.callee_symbol_id \
             LEFT JOIN project_files t ON t.id = e.callee_file_id \
             WHERE e.call_kind IN ('DIRECT', 'DYNAMIC') OR e.evidence LIKE 'new_expr:%' \
             ORDER BY 1",
        )
        .unwrap();
    statement
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

const PY_LIB: &str = "\
def from_one(): pass
def multi_a(): pass
def multi_b(): pass
def aliased(): pass
def inside(): pass
def tried(): pass
def typed(): pass
def by_alias(): pass
def by_getattr(): pass
def by_global(): pass
def starred(): pass
def by_globals(): pass
def unimported(): pass
";

const PY_OTHER: &str = "\
def enumerate(rows): pass
def sorted(rows): pass
def Renamed(): pass
def Widget(): pass
def placeholder(): pass
def elsewhere(): pass


class Bad:
    def iter(self, rows): pass
";

const PY_IMPORTS: &str = "\
import lib
from typing import TYPE_CHECKING
from lib import from_one
from lib import (
    multi_a,
    multi_b,
)
from lib import aliased as other_name
from other import enumerate

try:
    from lib import tried
except ImportError:
    tried = None

if TYPE_CHECKING:
    from lib import typed

by_alias = lib.by_alias
by_getattr = getattr(lib, \"by_getattr\")
Renamed = lib.from_one
placeholder = None


class Widget:
    pass


class Local:
    def helper(self): pass


def own(): pass


def setup():
    global by_global
    by_global = lib.by_global


def elsewhere_local():
    elsewhere = setup()


def p01(): from_one()
def p02(): multi_a()
def p03(): multi_b()
def p04(): other_name()
def p05():
    from lib import inside
    inside()
def p06(): tried()
def p07(): typed()
def p08(): by_alias()
def p09(): by_getattr()
def p10(): by_global()
def p11(): enumerate([])
def p12(): own()
def p13(): unimported()
def p14(): Renamed()
def p15(): placeholder()
def p16(): Widget()
def p17(): elsewhere()
def p18(): iter([])
def p19(): helper()
def p20(): sorted([])
";

#[test]
#[allow(non_snake_case)]
fn a_python_call_is_linked_only_to_a_name_the_file_is_given__slow() {
    let (_tmp, root) = indexed(&[
        ("lib.py", PY_LIB),
        ("other.py", PY_OTHER),
        ("a.py", PY_IMPORTS),
        ("pkg/__init__.py", ""),
        ("pkg/inner.py", "def relative(): pass\n"),
        (
            "pkg/user.py",
            "from .inner import relative\n\ndef p21(): relative()\n",
        ),
        (
            "star.py",
            "from lib import *\n\ndef s01(): starred()\ndef s02(): enumerate([])\n\
             def s03(): elsewhere()\ndef s04(): sorted([])\ndef s05(): iter([])\n",
        ),
        (
            "open.py",
            "globals().update(vars(__import__(\"lib\")))\n\n\
             def g01(): by_globals()\ndef g02(): enumerate([])\n",
        ),
        ("none.py", "def n01(): from_one()\n"),
    ]);
    assert_eq!(
        calls(&root),
        [
            "elsewhere_local:setup -> a.py",
            "g01:by_globals -> lib.py",
            "g02:enumerate -> UNRESOLVED",
            "n01:from_one -> UNRESOLVED",
            "p01:from_one -> lib.py",
            "p02:multi_a -> lib.py",
            "p03:multi_b -> lib.py",
            "p04:aliased -> lib.py",
            "p05:inside -> lib.py",
            "p06:tried -> lib.py",
            "p07:typed -> lib.py",
            "p08:by_alias -> lib.py",
            "p09:by_getattr -> lib.py",
            "p10:by_global -> lib.py",
            "p11:enumerate -> other.py",
            "p12:own -> a.py",
            "p13:unimported -> UNRESOLVED",
            "p14:Renamed -> UNRESOLVED",
            "p15:placeholder -> UNRESOLVED",
            "p16:Widget -> UNRESOLVED",
            "p17:elsewhere -> UNRESOLVED",
            "p18:iter -> UNRESOLVED",
            "p19:helper -> UNRESOLVED",
            "p20:sorted -> UNRESOLVED",
            "p21:relative -> pkg/inner.py",
            "s01:starred -> lib.py",
            "s02:enumerate -> UNRESOLVED",
            "s03:elsewhere -> other.py",
            "s04:sorted -> UNRESOLVED",
            "s05:iter -> UNRESOLVED",
        ]
    );
}

const TS_LIB: &str = "\
export function one() {}
export function two() {}
export function three() {}
export function four() {}
export function viaAlias() {}
export function fromPackage() {}
export function required() {}
export function destructured() {}
export function member() {}
export function multiline() {}
export function aliasedVar() {}
export function awaited() {}
export function assigned() {}
export function reexported() {}
export function ambient() {}
export function Ctor() {}
export function clearTimeout() {}
export function unimported() {}
export function Legacy() {}
export function Renamed() {}
export function literal() {}
export function Named() {}
export function toEntry() {}
";

const TS_MAIN: &str = "\
import { one } from './lib';
import {
  two,
  three,
} from './lib';
import { four as renamed } from './lib';
import dflt from './dflt';
import { viaAlias } from '@/lib';
import { fromPackage } from 'some-pkg';
import { Ctor } from './lib';
import required = require('./lib');
export { reexported } from './lib';

const { destructured } = require('./lib');
const member = require('./lib').member;
const _t = require('./lib');
const {
  multiline,
} = _t;
var aliasedVar = _t.aliasedVar;
const { awaited } = await import('./lib');
let assigned;
assigned = require('./lib').default;
declare const ambient: () => void;
const Renamed = _t.Different;
const literal = null;
class Named {}
class Shape {
  static helper() {}
}
function own() {}

function t01() { one(); }
function t02() { two(); }
function t03() { three(); }
function t04() { renamed(); }
function t05() { dflt(); }
function t06() { viaAlias(); }
function t07() { fromPackage(); }
function t08() { required(); }
function t09() { destructured(); }
function t10() { member(); }
function t11() { multiline(); }
function t12() { aliasedVar(); }
function t13() { awaited(); }
function t14() { assigned(); }
function t15() { reexported(); }
function t16() { ambient(); }
function t17() { own(); }
function t18() { new Ctor(); }
function t19() { clearTimeout(0); }
function t20() { unimported(); }
function t21() { new Legacy(); }
function t22() { helper(); }
function t23() { Renamed(); }
function t24() { literal(); }
function t25() { Named(); }
function t26() { globalOne(); }
";

#[test]
#[allow(non_snake_case)]
fn a_script_call_is_linked_only_to_a_name_the_file_is_given__slow() {
    let (_tmp, root) = indexed(&[
        ("lib.ts", TS_LIB),
        ("dflt.ts", "export default function dflt() {}\n"),
        ("main.ts", TS_MAIN),
        (
            "parts.tsx",
            "export function Imported() { return null; }\n\
             export function Unimported() { return null; }\n\
             export function toRow() {}\n",
        ),
        (
            "view.tsx",
            "import { Imported, toRow } from './parts';\n\n\
             function v01() { return <Imported />; }\n\
             function v02() { return <Unimported />; }\n\
             function v03(list) { return list.map(toEntry); }\n\
             function v04(list) { return list.map(toRow); }\n",
        ),
        // Scripts of a page: no import, export or `require`.
        (
            "shared.js",
            "function globalOne() {}\nfunction globalTwo() {}\n",
        ),
        (
            "page.js",
            "function j01() { globalOne(); }\nfunction j02() { new globalTwo(); }\n\
             function j03() { unimported(); }\nfunction j04() { exported(); }\n",
        ),
        (
            "mod.js",
            "function exported() {}\nexports.exported = exported;\n",
        ),
        (
            "cjs.js",
            "const fs = require('fs');\nfunction j05() { globalOne(); }\n",
        ),
    ]);
    assert_eq!(
        calls(&root),
        [
            "j01:globalOne -> shared.js",
            "j02:globalTwo -> shared.js",
            "j03:unimported -> UNRESOLVED",
            "j04:exported -> UNRESOLVED",
            "j05:globalOne -> UNRESOLVED",
            "t01:one -> lib.ts",
            "t02:two -> lib.ts",
            "t03:three -> lib.ts",
            "t04:four -> lib.ts",
            "t05:dflt -> dflt.ts",
            "t06:viaAlias -> lib.ts",
            "t07:fromPackage -> lib.ts",
            "t08:required -> lib.ts",
            "t09:destructured -> lib.ts",
            "t10:member -> lib.ts",
            "t11:multiline -> lib.ts",
            "t12:aliasedVar -> lib.ts",
            "t13:awaited -> lib.ts",
            "t14:assigned -> lib.ts",
            "t15:reexported -> lib.ts",
            "t16:ambient -> lib.ts",
            "t17:own -> main.ts",
            "t18:Ctor -> lib.ts",
            "t19:clearTimeout -> UNRESOLVED",
            "t20:unimported -> UNRESOLVED",
            "t21:Legacy -> UNRESOLVED",
            "t22:helper -> UNRESOLVED",
            "t23:Renamed -> UNRESOLVED",
            "t24:literal -> UNRESOLVED",
            "t25:Named -> UNRESOLVED",
            "t26:globalOne -> UNRESOLVED",
            "v01:Imported -> parts.tsx",
            "v02:Unimported -> UNRESOLVED",
            "v04:toRow -> parts.tsx",
        ]
    );
}

const MANIFEST: &str = "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n\
                        [dependencies]\noutside = \"1\"\n";

const RS_API: &str = "\
pub fn used() {}
pub fn grouped_a() {}
pub fn grouped_b() {}
pub fn renamed() {}
pub fn inside() {}
pub fn faced() {}
pub fn ext_named() {}
pub fn no_use() {}
pub fn globbed() {}
pub fn shade() {}
pub fn Ok(_value: ()) {}
pub enum Shade {}
pub struct Tool;
impl Tool {
    pub fn method_only() {}
}
";

#[test]
#[allow(non_snake_case)]
fn a_rust_glob_from_outside_brings_in_no_function_of_the_project__slow() {
    let (_tmp, root) = indexed(&[
        ("Cargo.toml", MANIFEST),
        (
            "src/lib.rs",
            "pub mod a;\npub mod api;\npub mod b;\npub mod c;\npub mod d;\npub mod e;\n\
             pub mod f;\npub mod facade;\npub mod g;\npub mod h;\npub mod i;\npub mod j;\n\
             pub mod k;\npub mod l;\n",
        ),
        ("src/api.rs", RS_API),
        ("src/facade.rs", "pub use crate::api::faced;\n"),
        (
            "src/a.rs",
            "use crate::api::used;\nuse crate::api::{grouped_a, grouped_b};\n\
             use crate::api::renamed as other_name;\nuse crate::facade::faced;\n\
             use outside::ext_named;\n\nfn own() {}\n\n\
             pub fn r01() { used() }\npub fn r02() { grouped_a() }\n\
             pub fn r03() { grouped_b() }\npub fn r04() { other_name() }\n\
             pub fn r05() {\n    use crate::api::inside;\n    inside()\n}\n\
             pub fn r06() { faced() }\npub fn r07() { own() }\n\
             pub fn r08() { ext_named() }\npub fn r09() { no_use() }\n\
             pub fn r10() { assert!(used() == ()) }\npub fn r11() { Ok(()) }\n",
        ),
        (
            "src/b.rs",
            "use crate::api::*;\n\npub fn g01() { globbed() }\npub fn g02() { Ok(()) }\n",
        ),
        (
            "src/c.rs",
            "use std::fmt::*;\n\npub fn e01() { Ok(()) }\npub fn e02() { globbed() }\n",
        ),
        (
            "src/d.rs",
            "use outside::*;\n\npub fn e03() { globbed() }\n",
        ),
        (
            "src/e.rs",
            "use core::{fmt::*, ops::*};\n\npub fn e04() { globbed() }\n",
        ),
        (
            "src/f.rs",
            "use std::fmt::*;\nuse crate::api::*;\n\npub fn m01() { globbed() }\n",
        ),
        (
            "src/g.rs",
            "use crate::api::globbed;\nfn beside() {}\n\n\
             #[cfg(test)]\nmod tests {\n    use super::*;\n\n    \
             fn m02() { beside() }\n    fn m03() { globbed() }\n}\n",
        ),
        (
            "src/h.rs",
            "use crate::api::Shade;\nuse Shade::*;\n\npub fn m04() { shade() }\n",
        ),
        (
            "src/i.rs",
            "mod child;\nuse child::*;\n\npub fn m05() { kid() }\n",
        ),
        ("src/i/child.rs", "pub fn kid() {}\n"),
        (
            "src/j.rs",
            "use super::api::*;\n\npub fn m06() { globbed() }\n",
        ),
        (
            "src/k.rs",
            "use self::inner::*;\n\nmod inner {\n    pub fn within() {}\n}\n\n\
             pub fn m07() { within() }\n",
        ),
        (
            "src/l.rs",
            "pub fn n01() { globbed() }\npub fn n02() { method_only() }\n\
             pub fn n03() { Ok(()) }\n",
        ),
    ]);
    assert_eq!(
        calls(&root),
        [
            "e01:Ok -> UNRESOLVED",
            "e02:globbed -> UNRESOLVED",
            "e03:globbed -> UNRESOLVED",
            "e04:globbed -> UNRESOLVED",
            "g01:globbed -> src/api.rs",
            "g02:Ok -> src/api.rs",
            "m01:globbed -> src/api.rs",
            "m02:beside -> src/g.rs",
            "m03:globbed -> src/api.rs",
            "m04:shade -> src/api.rs",
            "m05:kid -> src/i/child.rs",
            "m06:globbed -> src/api.rs",
            "m07:within -> src/k.rs",
            "n01:globbed -> UNRESOLVED",
            "n02:method_only -> UNRESOLVED",
            "n03:Ok -> UNRESOLVED",
            "r01:used -> src/api.rs",
            "r02:grouped_a -> src/api.rs",
            "r03:grouped_b -> src/api.rs",
            "r04:renamed -> src/api.rs",
            "r05:inside -> src/api.rs",
            "r06:faced -> src/api.rs",
            "r07:own -> src/a.rs",
            "r08:ext_named -> UNRESOLVED",
            "r09:no_use -> UNRESOLVED",
            "r10:used -> src/api.rs",
            "r11:Ok -> UNRESOLVED",
        ]
    );
}

#[test]
#[allow(non_snake_case)]
fn an_incremental_index_gives_the_rows_of_a_full_one__slow() {
    let (_tmp, root) = indexed(&[
        (
            "shared.js",
            "function globalOne() {}\nfunction globalTwo() {}\n",
        ),
        ("page.js", "function j01() { globalOne(); }\n"),
        ("lib.py", "def load(): pass\ndef save(): pass\n"),
        (
            "run.py",
            "from lib import load\n\ndef run():\n    load()\n    save()\n",
        ),
    ]);
    // The target script becomes a module, a caller appears and an import goes.
    write(
        &root,
        "shared.js",
        "export function globalOne() {}\nexport function globalTwo() {}\n",
    );
    write(&root, "other.js", "function j02() { globalTwo(); }\n");
    write(
        &root,
        "run.py",
        "from lib import save\n\ndef run():\n    load()\n    save()\n",
    );
    ledgerful(&root, &["index", "--incremental"]);
    let incremental = calls(&root);
    ledgerful(&root, &["index"]);
    assert_eq!(incremental, calls(&root));
    assert_eq!(
        incremental,
        [
            "j01:globalOne -> UNRESOLVED",
            "j02:globalTwo -> UNRESOLVED",
            "run:load -> UNRESOLVED",
            "run:save -> lib.py",
        ]
    );
}
