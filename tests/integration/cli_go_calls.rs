//! 0863: `package.Function()` of Go goes to the function of that package.

use crate::common::{git_add_and_commit, nested_repo_root, run_cli_isolated, setup_git_repo};
use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};
use tempfile::{TempDir, tempdir};

const GO_MOD: &str = "module ex.com/shop\n\ngo 1.22\n";
const PAY: &str = "package api\n\nfunc Checkout() {}\n";
const MAIN: &str = r#"package main

import (
	"net/http"

	"ex.com/shop/api"
)

var last = api.Total()

func pay(w http.ResponseWriter, r *http.Request) {
	api.Checkout()
}

func main() {
	http.HandleFunc("/pay", pay)
}
"#;
const TOTAL: &str = "package api\n\nfunc Total() int { return 0 }\n";
const LINK: &str = "main.go:pay -> api/pay.go:Checkout";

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

fn json(root: &Path, args: &[&str]) -> Value {
    let stdout = ledgerful(root, args);
    serde_json::from_str(&stdout).unwrap_or_else(|e| panic!("{args:?}: {e}: {stdout}"))
}

fn project() -> (TempDir, PathBuf) {
    let tmp = tempdir().unwrap();
    let root = nested_repo_root(tmp.path());
    setup_git_repo(&root);
    write(&root, ".git/info/exclude", "home/\n.ledgerful/\n");
    write(&root, "go.mod", GO_MOD);
    write(&root, "api/pay.go", PAY);
    write(&root, "api/total.go", TOTAL);
    write(&root, "main.go", MAIN);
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
         WHERE c.symbol_name IN ('Checkout', 'Total')",
    )
}

/// The calls outside every function.
fn uses(root: &Path) -> Vec<String> {
    rows(
        root,
        "SELECT f.file_path || ' -> ' || c.qualified_name FROM file_uses u \
         JOIN project_files f ON f.id = u.file_id \
         JOIN project_symbols c ON c.id = u.callee_symbol_id",
    )
}

#[test]
#[allow(non_snake_case)]
fn a_package_call_links_its_function__slow() {
    let (_tmp, root) = project();
    assert_eq!(links(&root), [LINK]);
    assert_eq!(uses(&root), ["main.go -> Total"]);
    let callers = ledgerful(&root, &["ask", "who calls Checkout"]);
    assert!(
        !callers.contains("No structural results found"),
        "{callers}"
    );
    assert!(callers.contains("pay"), "{callers}");

    write(
        &root,
        "api/pay.go",
        "package api\n\nfunc Checkout() { println() }\n",
    );
    let context = json(&root, &["change-context", "--json"]);
    let read: Vec<&str> = context["readSet"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|row| row["path"].as_str())
        .collect();
    assert!(read.contains(&"main.go"), "{context}");
    let endpoints = json(&root, &["endpoints", "--changed", "--json"]);
    assert_eq!(endpoints["results"][0]["path"], "/pay", "{endpoints}");

    // Removed: with the index of before the change, and with a newer one.
    write(&root, "api/pay.go", "package api\n\nfunc Other() {}\n");
    for pass in ["old index", "new index"] {
        let endpoints = json(&root, &["endpoints", "--changed", "--json"]);
        assert_eq!(
            endpoints["results"][0]["path"], "/pay",
            "{pass}: {endpoints}"
        );
        ledgerful(&root, &["index", "--incremental"]);
    }
}

#[test]
#[allow(non_snake_case)]
fn an_incremental_index_follows_a_package_call__slow() {
    let (_tmp, root) = project();
    let check = |path: &str, content: &str, expected: &[&str]| {
        write(&root, path, content);
        ledgerful(&root, &["index", "--incremental"]);
        assert_eq!(links(&root), expected, "incremental: {path}: {content}");
        ledgerful(&root, &["index", "--analyze-graph"]);
        assert_eq!(links(&root), expected, "full: {path}: {content}");
    };
    // Only the caller.
    check("main.go", &MAIN.replace("api.Checkout()", ""), &[]);
    check("main.go", MAIN, &[LINK]);
    // Only the file of the callee, also its package clause.
    check("api/pay.go", "package api\n", &[]);
    check("api/pay.go", PAY, &[LINK]);
    check("api/pay.go", "package other\n\nfunc Checkout() {}\n", &[]);
    check("api/pay.go", PAY, &[LINK]);
    // Only go.mod.
    check("go.mod", "module ex.com/moved\n\ngo 1.22\n", &[]);
    check("go.mod", GO_MOD, &[LINK]);
}

const STORE: &str = r#"package store

type Repo struct{}

func (r *Repo) Fetch(id int) int { return id }

func (r *Repo) Save(id int) int { return id }

type Cache struct{}

func (c *Cache) Save(id int) int { return id + 1 }

type Loader interface {
	Fetch(id int) int
}

type Saver interface {
	Save(id int) int
}

func SamePkg(r *Repo) int { return r.Save(9) }

type Store = Repo

var (
	Default = &Repo{}
)
"#;
const HOLDER: &str = "package store\n\ntype Holder struct{ S *Repo }\n";
const OTHER: &str = "package other\n\ntype Unrelated struct{}\n\nfunc (u Unrelated) Close() {}\n";
const RECEIVERS: &str = r#"package main

import (
	"os"

	"ex.com/shop/store"
)

func uniqueParam(r *store.Repo) int { return r.Fetch(1) }

func ambiguousParam(r *store.Repo) int { return r.Save(1) }

func ambiguousLocal() int {
	c := &store.Cache{}
	return c.Save(2)
}

func viaIfaceOne(l store.Loader) int { return l.Fetch(3) }

func viaIfaceTwo(s store.Saver) int { return s.Save(4) }

func held(h store.Holder) int { return h.S.Save(5) }

func foreign(f *os.File) { f.Close() }

func main() {}
"#;

fn method_links(root: &Path) -> Vec<String> {
    rows(
        root,
        "SELECT DISTINCT s.symbol_name || ' -> ' || c.qualified_name \
         FROM structural_edges e \
         JOIN project_symbols s ON s.id = e.caller_symbol_id \
         JOIN project_symbols c ON c.id = e.callee_symbol_id \
         WHERE c.symbol_name IN ('Fetch', 'Save', 'Close')",
    )
}

#[test]
#[allow(non_snake_case)]
fn a_go_method_call_follows_the_type_of_its_receiver__slow() {
    let tmp = tempdir().unwrap();
    let root = nested_repo_root(tmp.path());
    setup_git_repo(&root);
    write(&root, ".git/info/exclude", "home/\n.ledgerful/\n");
    write(&root, "go.mod", GO_MOD);
    write(&root, "store/store.go", STORE);
    write(&root, "store/holder.go", HOLDER);
    write(&root, "other/other.go", OTHER);
    write(&root, "main.go", RECEIVERS);
    git_add_and_commit(&root, "initial");
    ledgerful(&root, &["init"]);
    ledgerful(&root, &["index", "--analyze-graph"]);

    let expected = |held: &str| {
        let mut links = vec![
            "SamePkg -> Repo.Save".to_string(),
            "ambiguousLocal -> Cache.Save".to_string(),
            "ambiguousParam -> Repo.Save".to_string(),
            format!("held -> {held}.Save"),
            "uniqueParam -> Repo.Fetch".to_string(),
            "viaIfaceOne -> Loader.Fetch".to_string(),
            "viaIfaceTwo -> Saver.Save".to_string(),
        ];
        links.sort();
        links
    };
    assert_eq!(method_links(&root), expected("Repo"));

    // Only a file without a method or a call changes: a field gets another type.
    write(
        &root,
        "store/holder.go",
        &HOLDER.replace("S *Repo }", "S *Cache }"),
    );
    ledgerful(&root, &["index", "--incremental"]);
    assert_eq!(method_links(&root), expected("Cache"), "incremental");
    ledgerful(&root, &["index", "--analyze-graph"]);
    assert_eq!(method_links(&root), expected("Cache"), "full");

    // An index of before the facts, and one with those of 0877, read the Go
    // files again.
    for older in [
        "DELETE FROM index_metadata WHERE key = 'go_facts'; \
         UPDATE project_symbols SET metadata = NULL",
        "UPDATE index_metadata SET value = '1' WHERE key = 'go_facts'",
    ] {
        let state = root.join(".ledgerful").join("state");
        let conn = rusqlite::Connection::open(state.join("ledger.db")).unwrap();
        conn.execute_batch(&format!(
            "PRAGMA foreign_keys = OFF; {older}; \
             DELETE FROM project_symbols WHERE symbol_name IN ('Store', 'Default')"
        ))
        .unwrap();
        drop(conn);
        ledgerful(&root, &["index", "--incremental"]);
        assert_eq!(method_links(&root), expected("Cache"), "{older}");
        // 0879: with the rows of an alias and of a variable of a block.
        assert_eq!(
            rows(
                &root,
                "SELECT symbol_name || ' ' || symbol_kind FROM project_symbols \
                 WHERE symbol_name IN ('Store', 'Default')",
            ),
            ["Default Variable", "Store Type"],
            "{older}"
        );
    }
}

const DECLARED: &str = r#"package store

type Repo struct{}

type Store = Repo

var (
	Default = &Repo{}
	Backup  Repo
)

func Helper() {
	var (
		local = 1
	)
	_ = local
}
"#;

#[test]
#[allow(non_snake_case)]
fn a_removed_go_alias_and_block_variable_are_named__slow() {
    let tmp = tempdir().unwrap();
    let root = nested_repo_root(tmp.path());
    setup_git_repo(&root);
    write(&root, ".git/info/exclude", "home/\n.ledgerful/\n");
    write(&root, "go.mod", GO_MOD);
    write(&root, "store/store.go", DECLARED);
    git_add_and_commit(&root, "initial");
    ledgerful(&root, &["init"]);
    ledgerful(&root, &["index", "--analyze-graph"]);

    write(
        &root,
        "store/store.go",
        &DECLARED
            .replace("type Store = Repo\n", "")
            .replace("\tDefault = &Repo{}\n", "")
            .replace("local = 1", "local = 2"),
    );
    let context = json(&root, &["change-context", "--json"]);
    let reasons: Vec<&str> = context["riskReasons"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|reason| reason.as_str())
        .collect();
    for expected in [
        "Public symbol removed: Store",
        "Public symbol removed: Default",
    ] {
        assert!(reasons.contains(&expected), "{expected}: {context}");
    }
    // The declarations that stay, and a local one, are not named.
    for kept in [": Repo", ": Backup", ": local"] {
        assert!(
            !reasons.iter().any(|reason| reason.ends_with(kept)),
            "{kept}: {context}"
        );
    }
}

const UNIX: &str = "//go:build unix\n\npackage plat\n\ntype Lock struct{}\n\n\
    func (l *Lock) Hold() {}\n\nfunc Open() int { return 1 }\n";
const WINDOWS: &str = "package plat\n\ntype Lock struct{}\n\n\
    func (l *Lock) Hold() {}\n\nfunc Open() int { return 2 }\n";
const STARTS: &str = r#"package main

import "ex.com/shop/plat"

var first = plat.Open()

func start() { plat.Open() }

func hold(l *plat.Lock) { l.Hold() }
"#;
const UNIX_FILE: &str = "plat/open_unix.go";
const WINDOWS_FILE: &str = "plat/open_windows.go";

/// Each link and each use of a file, with the status: a row for each, so none
/// is listed twice.
fn twin_rows(root: &Path) -> Vec<String> {
    let mut found = rows(
        root,
        "SELECT s.symbol_name || ' -> ' || IFNULL(g.file_path || ':' || c.qualified_name, \
                e.unresolved_callee) || ' ' || e.resolution_status \
         FROM structural_edges e \
         JOIN project_symbols s ON s.id = e.caller_symbol_id \
         LEFT JOIN project_symbols c ON c.id = e.callee_symbol_id \
         LEFT JOIN project_files g ON g.id = e.callee_file_id",
    );
    found.extend(rows(
        root,
        "SELECT f.file_path || ' uses ' || g.file_path || ':' || c.qualified_name \
         FROM file_uses u \
         JOIN project_files f ON f.id = u.file_id \
         JOIN project_symbols c ON c.id = u.callee_symbol_id \
         JOIN project_files g ON g.id = c.file_id",
    ));
    found
}

/// The rows of [`STARTS`] when each of `files` has `Open` and `Lock.Hold`.
fn linked(files: &[&str]) -> Vec<String> {
    let mut edges = Vec::new();
    let mut uses = Vec::new();
    for file in files {
        edges.push(format!("hold -> {file}:Lock.Hold RESOLVED"));
        edges.push(format!("start -> {file}:Open RESOLVED"));
        uses.push(format!("main.go uses {file}:Open"));
    }
    edges.sort();
    uses.sort();
    edges.extend(uses);
    edges
}

#[test]
#[allow(non_snake_case)]
fn a_go_function_written_for_each_system_is_linked_in_each__slow() {
    let tmp = tempdir().unwrap();
    let root = nested_repo_root(tmp.path());
    setup_git_repo(&root);
    write(&root, ".git/info/exclude", "home/\n.ledgerful/\n");
    write(&root, "go.mod", GO_MOD);
    write(&root, UNIX_FILE, UNIX);
    write(&root, WINDOWS_FILE, WINDOWS);
    write(&root, "main.go", STARTS);
    git_add_and_commit(&root, "initial");
    ledgerful(&root, &["init"]);
    ledgerful(&root, &["index", "--analyze-graph"]);
    let both = linked(&[UNIX_FILE, WINDOWS_FILE]);
    assert_eq!(twin_rows(&root), both);

    // A caller is named once, though it has a link to each.
    let callers = ledgerful(&root, &["ask", "who calls Open"]);
    assert_eq!(
        callers.matches("`start` in main.go").count(),
        1,
        "{callers}"
    );
    let used = "main.go (line 5, outside any function)";
    assert_eq!(callers.matches(used).count(), 1, "{callers}");

    // A change of either one names the caller.
    for (path, content) in [(UNIX_FILE, UNIX), (WINDOWS_FILE, WINDOWS)] {
        write(&root, path, &content.replace("return ", "return 1"));
        let context = json(&root, &["change-context", "--json"]);
        let read: Vec<&str> = context["readSet"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|row| row["path"].as_str())
            .collect();
        assert!(read.contains(&"main.go"), "{path}: {context}");
        write(&root, path, content);
    }

    // An index of the rules before reads as incomplete and gets the links,
    // also when no file changed.
    let state = root.join(".ledgerful").join("state");
    let conn = rusqlite::Connection::open(state.join("ledger.db")).unwrap();
    conn.execute_batch(
        "UPDATE structural_edges SET callee_symbol_id = NULL, callee_file_id = NULL, \
            unresolved_callee = 'Open', resolution_status = 'AMBIGUOUS'; \
         UPDATE index_metadata SET value = '36' WHERE key = 'call_graph_built'",
    )
    .unwrap();
    drop(conn);
    ledgerful(&root, &["index", "--incremental"]);
    assert_eq!(twin_rows(&root), both);

    // A twin is changed, removed and added.
    let check = |content: Option<&str>, expected: &[String]| {
        match content {
            Some(content) => write(&root, WINDOWS_FILE, content),
            None => fs::remove_file(root.join(WINDOWS_FILE)).unwrap(),
        }
        ledgerful(&root, &["index", "--incremental"]);
        assert_eq!(twin_rows(&root), expected, "incremental: {content:?}");
        ledgerful(&root, &["index", "--analyze-graph"]);
        assert_eq!(twin_rows(&root), expected, "full: {content:?}");
    };
    check(Some(&WINDOWS.replace("return 2", "return 3")), &both);
    check(None, &linked(&[UNIX_FILE]));
    check(Some(WINDOWS), &both);
}

const ROUTES: &str = r#"package main

import "github.com/gin-gonic/gin"

func auth(c *gin.Context) {}
func pay(c *gin.Context)  {}

func main() {
	r := gin.Default()
	v1 := r.Group("/v1")
	v1.POST("/pay", auth, pay)
}
"#;

/// 0883: an index of before reads the Go files again, and with them the routes.
#[test]
#[allow(non_snake_case)]
fn an_index_of_before_reads_the_go_routes_again__slow() {
    let (_tmp, root) = project();
    write(&root, "routes/main.go", ROUTES);
    git_add_and_commit(&root, "routes");
    ledgerful(&root, &["index", "--analyze-graph"]);
    let gin = |root: &Path| {
        json(root, &["endpoints", "--json"])["results"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|route| route["framework"] == "gin")
            .map(|route| {
                format!(
                    "{} {} {} {}",
                    route["method"], route["path"], route["handler"], route["mountPrefix"]
                )
            })
            .collect::<Vec<_>>()
    };
    let expected = [r#""POST" "/pay" "pay" "/v1""#];
    assert_eq!(gin(&root), expected);

    let state = root.join(".ledgerful").join("state");
    let conn = rusqlite::Connection::open(state.join("ledger.db")).unwrap();
    conn.execute_batch(
        "UPDATE index_metadata SET value = '2' WHERE key = 'go_facts'; \
         UPDATE api_routes SET handler_symbol_name = 'auth', mount_prefix = NULL",
    )
    .unwrap();
    drop(conn);
    ledgerful(&root, &["index", "--incremental"]);
    assert_eq!(gin(&root), expected);
}
