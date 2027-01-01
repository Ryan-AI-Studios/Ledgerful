//! 0904: Python code names a class through its module, `lib.Kit`. The object
//! that it makes and a written type of that form count as with the plain name.
//! In doubt nothing is linked.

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

/// `file:caller -> file:callee` of every link to a `run`.
fn links(root: &Path) -> Vec<String> {
    let conn = rusqlite::Connection::open(root.join(".ledgerful").join("state").join("ledger.db"))
        .unwrap();
    let mut statement = conn
        .prepare(
            "SELECT DISTINCT f.file_path || ':' || s.qualified_name || ' -> ' \
             || g.file_path || ':' || c.qualified_name FROM structural_edges e \
             JOIN project_symbols s ON s.id = e.caller_symbol_id \
             JOIN project_files f ON f.id = s.file_id \
             JOIN project_symbols c ON c.id = e.callee_symbol_id \
             JOIN project_files g ON g.id = c.file_id \
             WHERE c.symbol_name = 'run'",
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

const MODELS: &str = r#"from typing import Self


class Kit:
    def run(self):
        return 1

    def copy(self) -> Self:
        return self


class Base:
    def run(self):
        return 2


class Child(Base):
    pass


class Sub(Kit):
    def run(self):
        return 3


class Outer:
    class Inner:
        def run(self):
            return 4


def make() -> Kit:
    return Kit()


def unwritten():
    pass


holder = make()
"#;

/// A class with methods of the same names, so that a link by the name alone
/// would show.
const OTHER: &str = r#"class Basket:
    def run(self):
        return 0

    def copy(self):
        return self
"#;

const PACKAGE: &str = "from .impl import Box\n";

const IMPL: &str = r#"class Box:
    def run(self):
        return 5
"#;

const FACTORY: &str = r#"from typing import TYPE_CHECKING, Optional

if TYPE_CHECKING:
    from shop import models


def plain() -> models.Kit:
    pass


def quoted() -> "models.Kit | None":
    pass


def optional() -> Optional[models.Kit]:
    pass


async def later() -> "models.Kit":
    pass
"#;

const APP: &str = r#"import shop.models
import shop.models as alias
import pack
import numpy as np
from typing import Optional
from shop import models
from shop.factory import later, optional, plain, quoted
from shop.models import Kit


def constructed():
    kit = models.Kit()
    kit.run()


def renamed():
    kit = alias.Kit()
    kit.run()


def dotted():
    kit = shop.models.Kit()
    kit.run()


def in_place():
    models.Kit().run()


def in_place_dotted():
    shop.models.Kit().run()


def from_above():
    kit = models.Child()
    kit.run()


def from_above_in_place():
    models.Child().run()


def passed_on():
    box = pack.Box()
    box.run()


def passed_on_type(box: pack.Box):
    box.run()


def parameter(kit: models.Kit):
    kit.run()


def quoted_parameter(kit: "models.Kit" = None):
    kit.run()


def or_none(kit: models.Kit | None):
    kit.run()


def maybe(kit: Optional[models.Kit]):
    kit.run()


def generic(kit: models.Kit[int]):
    kit.run()


def dotted_parameter(kit: shop.models.Kit):
    kit.run()


def variable(source):
    kit: models.Kit = source.get()
    kit.run()


def made_before_the_type():
    kit: Kit = models.Sub()
    kit.run()


def return_type():
    kit = plain()
    kit.run()


def quoted_return_type():
    kit = quoted()
    kit.run()


def optional_return_type():
    kit = optional()
    kit.run()


async def awaited_return_type():
    kit = await later()
    kit.run()


def module_function():
    kit = models.make()
    kit.run()


def method_of_the_object():
    kit = models.Kit().copy()
    kit.run()


def method_of_the_variable():
    first = models.Kit()
    kit = first.copy()
    kit.run()


class Made:
    def __init__(self):
        self.db = models.Kit()

    def use(self):
        self.db.run()


class InBody:
    db = models.Kit()

    def use(self):
        self.db.run()


class Written:
    db: "models.Kit"

    def use(self):
        self.db.run()


class Taken:
    def __init__(self, db: models.Kit):
        self.db = db

    def use(self):
        self.db.run()


class WrittenFromOutside:
    def __init__(self):
        self.db: Kit = np.Thing()

    def use(self):
        self.db.run()


# Nothing below is linked.
def a_parameter(models):
    kit = models.Kit()
    kit.run()


def a_parameter_in_place(models):
    models.Kit().run()


def a_local():
    models = object()
    kit = models.Kit()
    kit.run()


def a_class_in_a_class():
    from shop.models import Outer

    kit = Outer.Inner()
    kit.run()


def an_object():
    from shop.models import holder

    kit = holder.Kit()
    kit.run()


def an_object_type():
    from shop.models import holder

    def use(kit: holder.Kit):
        kit.run()


def a_module_outside(array: np.ndarray):
    array.run()


def made_outside():
    array = np.Thing()
    array.run()


def a_function_in_place():
    models.make().run()


def without_type():
    kit = models.unwritten()
    kit.run()


def bound_again():
    kit = models.Kit()
    kit = 1
    kit.run()


def assigned_on_the_variable():
    swapped = models.Kit()
    swapped.run = print
    swapped.run()


async def awaited_class():
    kit = await models.Kit()
    kit.run()
"#;

/// What the file assigns counts for all of it, so these have files of their own.
const ON_THE_CLASS: &str = r#"from shop import models

models.Kit.run = print


def use():
    kit = models.Kit()
    kit.run()


def typed(kit: models.Kit):
    kit.run()
"#;

const ON_THE_MODULE: &str = r#"from shop import models

models.Kit = object


def use():
    kit = models.Kit()
    kit.run()
"#;

const MODULE_BOUND_AGAIN: &str = r#"from shop import models

models = None or models


def use():
    models.Kit().run()
"#;

#[test]
#[allow(non_snake_case)]
fn python_calls_on_a_class_behind_a_module_are_linked__slow() {
    let (_tmp, root) = indexed(&[
        ("shop/__init__.py", ""),
        ("shop/models.py", MODELS),
        ("shop/other.py", OTHER),
        ("shop/factory.py", FACTORY),
        ("pack/__init__.py", PACKAGE),
        ("pack/impl.py", IMPL),
        ("app.py", APP),
        ("on_the_class.py", ON_THE_CLASS),
        ("on_the_module.py", ON_THE_MODULE),
        ("bound_again.py", MODULE_BOUND_AGAIN),
    ]);
    let to = |callee: &str, callers: &[&str]| -> Vec<String> {
        callers
            .iter()
            .map(|caller| format!("app.py:{caller} -> {callee}"))
            .collect()
    };
    let mut expected = to(
        "shop/models.py:Kit.run",
        &[
            // By the return type of `make` (0908).
            "a_function_in_place",
            "InBody.use",
            "Made.use",
            "Taken.use",
            "Written.use",
            "WrittenFromOutside.use",
            "awaited_return_type",
            "constructed",
            "dotted",
            "dotted_parameter",
            "generic",
            "in_place",
            "in_place_dotted",
            "maybe",
            "method_of_the_object",
            "method_of_the_variable",
            "module_function",
            "optional_return_type",
            "or_none",
            "parameter",
            "quoted_parameter",
            "quoted_return_type",
            "renamed",
            "return_type",
            "variable",
        ],
    );
    expected.extend(to(
        "shop/models.py:Base.run",
        &["from_above", "from_above_in_place"],
    ));
    expected.extend(to("shop/models.py:Sub.run", &["made_before_the_type"]));
    expected.extend(to("pack/impl.py:Box.run", &["passed_on", "passed_on_type"]));
    expected.sort();
    assert_eq!(links(&root), expected);
    ledgerful(&root, &["index", "--incremental"]);
    assert_eq!(links(&root), expected);
}

const ALONE: &str = r#"class Kit:
    def run(self):
        return 1
"#;

const USE: &str = r#"import lib


def constructed():
    kit = lib.Kit()
    kit.run()


def in_place():
    lib.Kit().run()


def typed(kit: "lib.Kit"):
    kit.run()


def a_parameter(lib):
    kit = lib.Kit()
    kit.run()
"#;

/// Without a second class of the method's name.
#[test]
#[allow(non_snake_case)]
fn the_only_class_behind_a_module_names_its_callers__slow() {
    let (_tmp, root) = indexed(&[("lib.py", ALONE), ("app.py", USE)]);
    let found = links(&root);
    for caller in ["constructed", "in_place", "typed"] {
        let link = format!("app.py:{caller} -> lib.py:Kit.run");
        assert!(found.contains(&link), "{found:?}");
    }
    write(&root, "lib.py", &ALONE.replace("return 1", "return None"));
    let text = ledgerful(&root, &["change-context", "--json", "--detail", "standard"]);
    let packet: serde_json::Value = serde_json::from_str(&text).unwrap();
    let reasons = packet["riskReasons"].as_array().unwrap();
    assert!(
        reasons
            .iter()
            .filter_map(|reason| reason.as_str())
            .any(|reason| reason.contains("calls run")),
        "{reasons:?}"
    );
}
