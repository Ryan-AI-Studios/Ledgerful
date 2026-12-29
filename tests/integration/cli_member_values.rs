//! 0846: with `Card.Header = Header;`, `<Card.Header />`, `Card.Header()` and
//! `new Card.Header()` go to `Header`.

use crate::common::{git_add_and_commit, nested_repo_root, run_cli_isolated, setup_git_repo};
use std::fs;
use std::path::{Path, PathBuf};
use tempfile::{TempDir, tempdir};

const HEADER: &str = "export function Header() { return null; }\n";
const FOOTER: &str = "export default function Footer() { return null; }\n";
const TITLE: &str = "export function Title() { return null; }\n";
/// Passes on `Title` to `card.tsx` and `Card` to `named.tsx`.
const BARREL: &str = "export { Title } from './title';\nexport { Card } from './card';\n";
/// The same name in another file, which nothing names.
const NAMESAKE: &str = "export function Header() { return null; }\n";

const CARD: &str = "import { Header } from './header';\n\
    import Footer from './footer';\n\
    import { Title } from './barrel';\n\
    function Body() { return null; }\n\
    const Side = () => null;\n\
    class Built { constructor() {} }\n\
    export function Card() { return null; }\n\
    Card.Header = Header;\n\
    Card.Footer = Footer;\n\
    Card.Title = Title;\n\
    Card.Body = Body;\n\
    Card.Side = Side;\n\
    Card.Built = Built;\n\
    export function local() { Card.Body(); return <Card.Side />; }\n\
    export default Card;\n";

const APP: &str = "import Card from './card';\n\
    export function page() { return <Card.Header />; }\n\
    export function call() { Card.Body(); }\n\
    export function side() { Card.Side(); }\n\
    export function foot() { return <Card.Footer />; }\n\
    export function title() { Card.Title(); }\n\
    export function make() { new Card.Built(); }\n\
    export function shadow(Card: any) { Card.Header(); }\n";

const NAMED: &str = "import { Card as Panel } from './barrel';\n\
    export function named() { return <Panel.Header />; }\n";

/// A value use is read for a `require` as for `X.name = function`.
const LIST_JS: &str = "function Entry() {}\n\
    function List() {}\n\
    List.Item = Entry;\n\
    module.exports = List;\n";
const USE_JS: &str = "const List = require('./list');\n\
    function handed(register) { register(List.Item); }\n\
    function run() { List.Item(); }\n";

/// Two that name each other.
const CIRCLE_JS: &str = "function One() {}\n\
    function Two() {}\n\
    One.other = Two;\n\
    Two.other = One;\n\
    function first() { One.other(); }\n\
    function second() { Two.other(); }\n";

/// Only `Panel.Ok` is followed, to show that `Panel` can have such names.
const REFUSED_JS: &str = "function Alpha() {}\n\
    function Beta() {}\n\
    function Gamma() {}\n\
    let Changed = function () {};\n\
    Changed = Beta;\n\
    function Panel() {}\n\
    class Box { static Fixed = Fixed; }\n\
    Panel.Assigned = Changed;\n\
    Panel.Twice = Alpha;\n\
    Panel.Twice = Beta;\n\
    function setup() { Panel.Inside = Alpha; }\n\
    if (Alpha) { Panel.Branch = Alpha; }\n\
    Object.assign(Panel, { Merged: Alpha });\n\
    Panel.Member = Box.Alpha;\n\
    Panel['Bracket'] = Alpha;\n\
    Box.Fixed = Alpha;\n\
    Panel.Ok = Gamma;\n\
    function use_them() {\n\
      Panel.Ok();\n\
      Panel.Assigned(); Panel.Twice(); Panel.Inside(); Panel.Branch();\n\
      Panel.Merged(); Panel.Member(); Panel.Bracket(); Box.Fixed();\n\
    }\n";

const FILES: [(&str, &str); 11] = [
    ("header.tsx", HEADER),
    ("footer.tsx", FOOTER),
    ("title.tsx", TITLE),
    ("barrel.ts", BARREL),
    ("other.tsx", NAMESAKE),
    ("card.tsx", CARD),
    ("app.tsx", APP),
    ("named.tsx", NAMED),
    ("list.js", LIST_JS),
    ("use.js", USE_JS),
    ("circle.js", CIRCLE_JS),
];

const LINKS: [&str; 13] = [
    "app.tsx:call -> card.tsx:Body",
    "app.tsx:foot -> footer.tsx:Footer",
    "app.tsx:make -> card.tsx:Built.constructor",
    "app.tsx:page -> header.tsx:Header",
    "app.tsx:side -> card.tsx:Side",
    "app.tsx:title -> title.tsx:Title",
    "card.tsx:local -> card.tsx:Body",
    "card.tsx:local -> card.tsx:Side",
    "circle.js:first -> circle.js:Two",
    "circle.js:second -> circle.js:One",
    "named.tsx:named -> header.tsx:Header",
    "use.js:handed -> list.js:Entry",
    "use.js:run -> list.js:Entry",
];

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

/// `file:caller -> file:callee` of every link from a function.
fn links(root: &Path) -> Vec<String> {
    rows(
        root,
        "SELECT DISTINCT f.file_path || ':' || s.qualified_name || ' -> ' \
                || g.file_path || ':' || c.qualified_name \
         FROM structural_edges e \
         JOIN project_symbols s ON s.id = e.caller_symbol_id \
         JOIN project_files f ON f.id = e.caller_file_id \
         JOIN project_symbols c ON c.id = e.callee_symbol_id \
         JOIN project_files g ON g.id = e.callee_file_id",
    )
}

#[test]
#[allow(non_snake_case)]
fn a_name_written_on_a_function_leads_to_its_value__slow() {
    let (_tmp, root) = project(&FILES);
    assert_eq!(links(&root), LINKS);
    // No symbol is made for `X.name`.
    let made = "SELECT qualified_name FROM project_symbols \
                WHERE qualified_name IN ('Card.Header', 'List.Item', 'One.other')";
    assert_eq!(rows(&root, made), Vec::<String>::new());
}

#[test]
#[allow(non_snake_case)]
fn an_assignment_that_is_not_sure_is_not_followed__slow() {
    let (_tmp, root) = project(&[("refused.js", REFUSED_JS)]);
    // `setup` uses `Alpha` as a value.
    assert_eq!(
        links(&root),
        [
            "refused.js:setup -> refused.js:Alpha",
            "refused.js:use_them -> refused.js:Gamma",
        ]
    );
    let kept = "SELECT DISTINCT unresolved_callee || ' ' || resolution_status \
                FROM structural_edges WHERE unresolved_callee LIKE 'Panel.%'";
    assert_eq!(
        rows(&root, kept),
        [
            "Panel.Assigned UNRESOLVED",
            "Panel.Bracket UNRESOLVED",
            "Panel.Branch UNRESOLVED",
            "Panel.Inside UNRESOLVED",
            "Panel.Member UNRESOLVED",
            "Panel.Merged UNRESOLVED",
            "Panel.Twice UNRESOLVED",
        ]
    );
}

#[test]
#[allow(non_snake_case)]
fn an_incremental_index_links_as_a_full_one_after_the_assignment_changed__slow() {
    let app = "import { Card } from './card';\n\
        export function page() { return <Card.Header />; }\n";
    let card = |line: &str| {
        format!(
            "import {{ Header }} from './header';\n\
             function Body() {{ return null; }}\n\
             export function Card() {{ return null; }}\n{line}\n\
             export function Frame() {{ return <Card.Header />; }}\n"
        )
    };
    let header = card("Card.Header = Header;");
    let body = card("Card.Header = Body;");
    let none = card("");
    let to_header = [
        "app.tsx:page -> header.tsx:Header",
        "card.tsx:Frame -> header.tsx:Header",
    ];
    let to_body = [
        "app.tsx:page -> card.tsx:Body",
        "card.tsx:Frame -> card.tsx:Body",
    ];
    let (_tmp, root) = project(&[
        ("header.tsx", HEADER),
        ("card.tsx", &none),
        ("app.tsx", app),
    ]);
    assert_eq!(links(&root), Vec::<String>::new());

    for (content, expected) in [
        (header.as_str(), &to_header[..]),
        (body.as_str(), &to_body[..]),
        (none.as_str(), &[][..]),
        (header.as_str(), &to_header[..]),
    ] {
        write(&root, "card.tsx", content);
        ledgerful(&root, &["index", "--incremental"]);
        assert_eq!(links(&root), expected, "incremental: {content}");
        ledgerful(&root, &["index", "--analyze-graph"]);
        assert_eq!(links(&root), expected, "full: {content}");
    }
}
