//! 0806: functions of one name in several inline modules of a Rust file each have
//! a row, and a path such as `super::small::add` leads to the right one.

use crate::common::{git_add_and_commit, nested_repo_root, run_cli_isolated, setup_git_repo};
use camino::Utf8PathBuf;
use ledgerful::config::model::Config;
use ledgerful::index::incremental::IncrementalSyncEngine;
use ledgerful::index::orchestrator::ProjectIndexer;
use ledgerful::state::storage::StorageManager;
use ledgerful::watch::batch::{WatchBatch, WatchEvent, WatchEventKind};
use std::fs;
use std::path::Path;
use tempfile::tempdir;

const PLAIN: &str = "\
pub fn open() {}
mod inner {
    pub fn open() {}
    pub fn go_inner() { open() }
    pub fn go_super() { super::open() }
}
pub fn go_root() { open() }
pub fn go_path() { inner::open() }
pub fn go_self() { self::inner::open() }
pub fn go_crate() { crate::plain::inner::open() }
";

const IMP: &str = "\
pub mod small { pub fn add() {} pub fn go_small() { add() } }
pub mod large { pub fn add() {} pub fn go_large() { add(); super::small::add() } }
pub mod scalar { pub fn add() {} pub fn go_scalar() { add(); super::large::add() } }
pub fn go_all() { small::add(); large::add(); scalar::add() }
";

/// `Text` is no type of the project, so nobody knows which `from` is meant.
const FAR: &str = "\
use crate::imp;
use crate::imp::small;
use crate::imp::large::add as add_large;
pub fn far_alias() { add_large() }
pub fn far_full() { crate::imp::small::add() }
pub fn far_module() { imp::large::add() }
pub fn far_used() { small::add() }
pub fn far_last() { crate::imp::scalar::add() }
use outside::Text;
impl From<u8> for Text { fn from(a: u8) -> Text { todo!() } }
pub fn far_outside() { Text::from(\"a\") }
";

/// Modules for several builds hold one function.
const BUILDS: &str = "\
#[cfg(unix)]
mod sys { pub fn read() {} }
#[cfg(windows)]
mod sys { pub fn read() {} }
#[cfg(unix)]
mod unix { pub fn write() {} }
#[cfg(windows)]
mod windows { pub fn write() {} }
#[cfg(unix)]
use unix::write;
#[cfg(windows)]
use windows::write;
pub fn go_sys() { sys::read() }
pub fn go_write() { write() }
";

const TESTED: &str = "\
pub fn save(a: u8) {}
pub mod option {
    pub fn save(a: Option<u8>) { a.map(super::save); }
    pub mod deep { pub fn save(a: u8) { super::save(Some(a)) } }
}
pub struct S;
impl S { pub fn make() {} }
#[cfg(test)]
mod tests {
    use super::*;
    fn save(a: u8, b: u8) {}
    #[test]
    fn t_own() { save(1, 2); }
    #[test]
    fn t_option() { option::save(None); super::save(1); }
    #[test]
    fn t_type() { super::S::make(); }
}
";

/// `Table::swap(self)` in the trait is the own `swap` of the type.
const TABLE: &str = "\
pub struct Table;
impl Table { pub fn swap(&self) {} }
pub struct Row;
impl Row { pub fn swap(&self) {} }
";
const REMAP: &str = "\
pub trait Remap { fn swap(&self); }
mod dense {
    use super::Remap;
    use crate::table::Table;
    impl Remap for Table {
        fn swap(&self) { Table::swap(self) }
    }
}
use crate::table::Table;
impl Table { pub fn sort() {} pub fn go_sort() { Table::sort() } }
mod all {
    use crate::table::*;
    impl super::Remap for Row {
        fn swap(&self) { Row::swap(self) }
    }
}
";

const LINKS: [&str; 26] = [
    "far:far_alias -> imp:large::add:2",
    "far:far_full -> imp:add:1",
    "far:far_last -> imp:scalar::add:3",
    "far:far_module -> imp:large::add:2",
    "far:far_used -> imp:add:1",
    "imp:go_all -> imp:add:1",
    "imp:go_all -> imp:large::add:2",
    "imp:go_all -> imp:scalar::add:3",
    "imp:go_large -> imp:add:1",
    "imp:go_large -> imp:large::add:2",
    "imp:go_scalar -> imp:large::add:2",
    "imp:go_scalar -> imp:scalar::add:3",
    "imp:go_small -> imp:add:1",
    "builds:go_sys -> builds:read:4",
    "builds:go_write -> builds:write:8",
    "plain:go_crate -> plain:inner::open:3",
    "plain:go_inner -> plain:inner::open:3",
    "plain:go_path -> plain:inner::open:3",
    "plain:go_root -> plain:open:1",
    "plain:go_self -> plain:inner::open:3",
    "plain:go_super -> plain:open:1",
    "tested:option::deep::save -> tested:option::save:3",
    "tested:option::save -> tested:save:1",
    "tested:t_option -> tested:option::save:3",
    "tested:t_option -> tested:save:1",
    "tested:t_own -> tested:tests::save:11",
];

fn ledgerful(root: &Path, args: &[&str]) {
    let (stdout, stderr, code) = run_cli_isolated(root, args);
    assert_eq!(code, 0, "{args:?}: stdout={stdout} stderr={stderr}");
}

/// `file:caller -> file:callee:line` of every link.
fn links(root: &Path) -> Vec<String> {
    let conn = rusqlite::Connection::open(root.join(".ledgerful").join("state").join("ledger.db"))
        .unwrap();
    let mut statement = conn
        .prepare(
            "SELECT DISTINCT replace(replace(f.file_path, 'src/', ''), '.rs', '') || ':' \
                    || s.qualified_name || ' -> ' \
                    || replace(replace(g.file_path, 'src/', ''), '.rs', '') || ':' \
                    || c.qualified_name || ':' || c.line_start \
             FROM structural_edges e \
             JOIN project_symbols s ON s.id = e.caller_symbol_id \
             JOIN project_files f ON f.id = e.caller_file_id \
             JOIN project_symbols c ON c.id = e.callee_symbol_id \
             JOIN project_files g ON g.id = e.callee_file_id",
        )
        .unwrap();
    let mut links: Vec<String> = statement
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    links.sort();
    links
}

#[test]
#[allow(non_snake_case)]
fn functions_of_inline_modules_are_told_apart__slow() {
    let tmp = tempdir().unwrap();
    let root = nested_repo_root(tmp.path());
    setup_git_repo(&root);
    let write = |path: &str, content: &str| {
        let path = root.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    };
    write(".git/info/exclude", "home/\n.ledgerful/\n");
    write(
        "Cargo.toml",
        "[package]\nname = \"x\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    );
    write(
        "src/lib.rs",
        "pub mod plain;\npub mod imp;\npub mod far;\npub mod builds;\npub mod tested;\npub mod table;\npub mod remap;\n",
    );
    write("src/plain.rs", PLAIN);
    write("src/imp.rs", IMP);
    write("src/far.rs", FAR);
    write("src/builds.rs", BUILDS);
    write("src/tested.rs", TESTED);
    write("src/table.rs", TABLE);
    write("src/remap.rs", REMAP);
    git_add_and_commit(&root, "initial");
    ledgerful(&root, &["init"]);
    ledgerful(&root, &["index", "--analyze-graph"]);

    let mut expected: Vec<String> = LINKS.iter().map(|link| link.to_string()).collect();
    expected.push("tested:t_type -> tested:S.make:7".to_string());
    expected.push("remap:Table.swap -> table:Table.swap:2".to_string());
    expected.push("remap:Row.swap -> table:Row.swap:4".to_string());
    expected.push("remap:Table.go_sort -> remap:Table.sort:10".to_string());
    expected.sort();
    assert_eq!(links(&root), expected);

    // Without the first of the three, the next one gets the bare name.
    write("src/imp.rs", IMP.split_once('\n').unwrap().1);
    ledgerful(&root, &["index", "--incremental"]);
    let after = links(&root);
    ledgerful(&root, &["index", "--analyze-graph"]);
    assert_eq!(after, links(&root));
    for link in [
        "far:far_alias -> imp:add:1",
        "imp:go_scalar -> imp:scalar::add:2",
    ] {
        assert!(after.iter().any(|found| found == link), "{link}: {after:?}");
    }

    // `watch` does not hand the calls of a function that goes to the one left.
    let utf8 = Utf8PathBuf::from_path_buf(root.clone()).unwrap();
    let database = root.join(".ledgerful/state/ledger.db");
    let storage = StorageManager::init(&database).unwrap();
    let indexer = ProjectIndexer::new(storage, utf8.clone(), Config::default());
    let mut engine = IncrementalSyncEngine::new(indexer, utf8.clone());
    write("src/imp.rs", "pub mod scalar { pub fn add() {} }\n");
    engine
        .process_batch(&WatchBatch::new(vec![WatchEvent {
            path: utf8.join("src/imp.rs"),
            kind: WatchEventKind::Modify,
        }]))
        .unwrap();
    drop(engine);
    let watched = links(&root);
    for caller in ["far:far_alias ", "far:far_module "] {
        assert!(
            !watched.iter().any(|link| link.starts_with(caller)),
            "{caller}: {watched:?}"
        );
    }
}

/// `main.rs` and `lib.rs` are both `crate`: a path of one stays in it. And a test
/// that imports a function of an inline module covers it.
#[test]
#[allow(non_snake_case)]
fn both_roots_and_tests_reach_their_inline_modules__slow() {
    let tmp = tempdir().unwrap();
    let root = nested_repo_root(tmp.path());
    setup_git_repo(&root);
    let write = |path: &str, content: &str| {
        let path = root.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    };
    write(".git/info/exclude", "home/\n.ledgerful/\n");
    write(
        "Cargo.toml",
        "[package]\nname = \"x\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    );
    write(
        "src/lib.rs",
        "pub mod imp;\npub mod inner {\n    pub fn open() {}\n}\n",
    );
    write(
        "src/main.rs",
        "mod inner {\n    pub fn open() {}\n}\npub fn open() {}\n\
         fn by_name() { inner::open(); }\n\
         fn by_self() { self::inner::open(); }\n\
         fn by_crate() { crate::inner::open(); }\n\
         fn main() {}\n",
    );
    write(
        "src/imp.rs",
        "pub mod small { pub fn add() {} }\npub mod large { pub fn add() {} }\n\
         #[cfg(test)]\nmod helpers { pub fn add() {} }\n",
    );
    write(
        "tests/adding.rs",
        "use x::imp::large::add;\n#[test]\nfn adds() { add(); }\n",
    );
    git_add_and_commit(&root, "initial");
    ledgerful(&root, &["init"]);
    ledgerful(&root, &["index", "--analyze-graph"]);

    let found: Vec<String> = links(&root)
        .into_iter()
        .filter(|link| link.starts_with("main:"))
        .collect();
    assert_eq!(
        found,
        [
            "main:by_crate -> main:inner::open:2",
            "main:by_name -> main:inner::open:2",
            "main:by_self -> main:inner::open:2",
        ]
    );

    let conn = rusqlite::Connection::open(root.join(".ledgerful").join("state").join("ledger.db"))
        .unwrap();
    let mut statement = conn
        .prepare(
            "SELECT s.qualified_name FROM test_mapping m \
             JOIN project_symbols s ON s.id = m.tested_symbol_id \
             JOIN project_symbols t ON t.id = m.test_symbol_id \
             WHERE m.mapping_kind = 'IMPORT' AND t.symbol_name = 'adds' ORDER BY 1",
        )
        .unwrap();
    let tested: Vec<String> = statement
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(tested, ["large::add"]);
}

/// The first function of a name has the bare name in the index, also when it is
/// private and the file passes on another one.
#[test]
#[allow(non_snake_case)]
fn a_re_export_says_which_function_is_meant__slow() {
    let tmp = tempdir().unwrap();
    let root = nested_repo_root(tmp.path());
    setup_git_repo(&root);
    let write = |path: &str, content: &str| {
        let path = root.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    };
    write(".git/info/exclude", "home/\n.ledgerful/\n");
    write(
        "Cargo.toml",
        "[package]\nname = \"x\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    );
    write(
        "src/lib.rs",
        "pub mod named;\npub mod globbed;\npub mod hidden;\npub mod user;\npub mod all;\n\
         pub mod api;\npub mod net;\npub mod client;\npub mod far;\n\
         pub mod one_open;\npub mod wide;\npub mod kind;\npub mod mock;\npub mod clock;\npub mod clocks;\npub mod kinds;\npub mod swapped;\n",
    );
    write(
        "src/named.rs",
        "mod raw { pub fn open() {} }\nmod safe { pub fn open() {} }\npub use safe::open;\n\
         pub fn by_self() { self::open() }\npub fn plain() { open() }\n\
         pub fn in_body() { use raw::open; open(); }\n\
         #[cfg(test)]\nmod tests {\n    use super::raw::open;\n    fn of_tests() { open() }\n}\n",
    );
    write(
        "src/globbed.rs",
        "mod raw { pub fn load() {} }\nmod safe { pub fn load() {} }\npub use self::safe::*;\n\
         pub fn plain_glob() { load() }\n\
         mod other {\n    use super::raw::load;\n    pub fn inner() { load() }\n}\n",
    );
    write(
        "src/hidden.rs",
        "mod one { pub fn lost() {} pub fn open() {} }\nmod two { pub fn lost() {} pub fn open() {} }\n\
         mod helped { pub fn help() {} }\npub use helped::*;\n\
         #[cfg(test)]\nmod tests { fn help() {} }\n",
    );
    write(
        "src/user.rs",
        "use crate::named;\nuse crate::named::open;\n\
         pub fn used() { open() }\n\
         pub fn full() { crate::named::open() }\n\
         pub fn through() { named::open() }\n\
         pub fn handed(x: Option<()>) { x.map(open); }\n\
         pub fn glob_full() { crate::globbed::load() }\n\
         pub fn nowhere() { crate::hidden::lost() }\n\
         pub fn helped() { crate::hidden::help() }\n",
    );
    write(
        "src/api.rs",
        "mod raw { pub fn send() {} }\nmod safe { pub fn send() {} }\n\
         pub mod front { pub use super::safe::send; }\npub use front::send;\n",
    );
    write(
        "src/net.rs",
        "pub mod sync { pub fn connect() {} }\npub mod aio { pub fn connect() {} }\n",
    );
    write(
        "src/far.rs",
        "mod one { pub fn open() {} }\nmod two { pub fn open() {} }\n\
         pub use crate::one_open::open;\n",
    );
    write("src/one_open.rs", "pub fn open() {}\n");
    // Which of the two is meant depends on the build.
    write(
        "src/swapped.rs",
        "#[cfg(not(test))]\nuse std::time::Instant;\n#[cfg(test)]\nuse crate::mock::Instant;\n\
         pub fn unknown() { Instant::now(); }\n\
         #[cfg(test)]\nmod tests { use super::*; use std::collections::*; }\n",
    );
    write(
        "src/kinds.rs",
        "pub struct Sort;\nimpl Sort { pub fn make() {} }\n\
         mod one { use super::Sort; pub fn sort_it() { Sort::make() } }\n\
         #[cfg(test)]\nmod tests { use crate::kinds::Sort; use crate::mock::*; }\n",
    );
    // The production code means the type of the standard library.
    write(
        "src/mock.rs",
        "pub struct Instant;\nimpl Instant { pub fn now() {} }\n",
    );
    let clock = "use std::time::Instant;\npub fn run() { Instant::now(); }\n\
         #[cfg(test)]\nmod tests {\n    use crate::mock::Instant;\n    use crate::mock::*;\n    \
             fn NAME() { Instant::now(); }\n}\n";
    write("src/clock.rs", &clock.replace("NAME", "faked"));
    write(
        "src/clocks.rs",
        &format!("{clock}mod p {{ fn same() {{}} }}\nmod q {{ fn same() {{}} }}\n")
            .replace("NAME", "mocked"),
    );
    write(
        "src/kind.rs",
        "pub struct Kind;\nimpl Kind { pub fn make() {} }\n\
         mod one { use super::Kind; pub fn go() { Kind::make() } }\n\
         mod two { pub fn go() {} }\npub fn start() {}\n\
         #[cfg(test)]\nmod tests { use crate::kind::Kind; fn of_kind() { Kind::make() } }\n",
    );
    write(
        "src/wide.rs",
        "mod one { pub fn open() {} }\nmod two { pub fn open() {} }\n\
         pub use crate::one_open::*;\npub use crate::hidden::*;\n",
    );
    write(
        "src/client.rs",
        "use crate::net::aio::*;\npub fn by_glob() { connect() }\n\
         pub fn by_far() { crate::far::open() }\n\
         pub fn by_wide() { crate::wide::open() }\n\
         pub fn by_kind() { crate::kind::start() }\n\
         mod inner {\n    use crate::net::sync::*;\n    pub fn inner_glob() { connect() }\n}\n\
         mod apart {\n    use other::*;\n    pub fn from_other() { connect() }\n}\n\
         pub fn outer() {\n    use crate::net::aio::*;\n    \
             fn nested() { use crate::net::sync::*; connect() }\n    connect()\n}\n\
         pub fn by_api() { crate::api::send() }\n\
         pub fn by_front() { crate::api::front::send() }\n",
    );
    write(
        "src/all.rs",
        "use crate::globbed::*;\npub fn glob_plain() { load() }\n",
    );
    git_add_and_commit(&root, "initial");
    ledgerful(&root, &["init"]);
    ledgerful(&root, &["index", "--analyze-graph"]);

    let expected = [
        "all:glob_plain -> globbed:safe::load:2",
        "client:by_api -> api:safe::send:2",
        "client:by_far -> one_open:open:1",
        "client:by_front -> api:safe::send:2",
        "client:by_glob -> net:aio::connect:2",
        "client:by_kind -> kind:start:5",
        "client:by_wide -> one_open:open:1",
        "client:inner_glob -> net:connect:1",
        "client:nested -> net:connect:1",
        "client:outer -> net:aio::connect:2",
        "clock:faked -> mock:Instant.now:2",
        "clocks:mocked -> mock:Instant.now:2",
        "globbed:inner -> globbed:load:1",
        "globbed:plain_glob -> globbed:safe::load:2",
        "kind:go -> kind:Kind.make:2",
        "kind:of_kind -> kind:Kind.make:2",
        "kinds:sort_it -> kinds:Sort.make:2",
        "named:by_self -> named:safe::open:2",
        "named:in_body -> named:open:1",
        "named:of_tests -> named:open:1",
        "named:plain -> named:safe::open:2",
        "user:full -> named:safe::open:2",
        "user:glob_full -> globbed:safe::load:2",
        "user:handed -> named:safe::open:2",
        "user:helped -> hidden:help:3",
        "user:through -> named:safe::open:2",
        "user:used -> named:safe::open:2",
    ];
    assert_eq!(links(&root), expected);
}
