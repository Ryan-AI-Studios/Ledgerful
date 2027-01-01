use super::*;
use crate::index::bindings::bindings_to_map;
use crate::index::module_path::derive_module_path;
use crate::index::references::extract_file_bindings;
use crate::index::resolve::{
    build_resolve_maps, file_facts, resolve_callee, resolve_candidate_from_row,
};

/// A file: its path, its text, and the functions it declares. `Type.name` is a
/// method. The text gives the bindings, or the manifest of a `Cargo.toml`.
type File = (&'static str, &'static str, &'static [&'static str]);

const MANIFEST: File = (
    "Cargo.toml",
    "[package]\nname = \"my-app\"\n[dependencies]\noutside = \"1\"\n",
    &[],
);

/// What the plain call `name()` of `caller` gives: a `path:function`, or
/// `AMBIGUOUS` or `UNRESOLVED`.
fn call(project: &[File], caller: &str, name: &str) -> String {
    answer(project, caller, name, resolve_callee)
}

/// The same for the tag `<name />`.
fn tag(project: &[File], caller: &str, name: &str) -> String {
    answer(project, caller, name, |input| resolve_tag(&input))
}

fn answer(
    project: &[File],
    caller: &str,
    name: &str,
    resolve: impl FnOnce(ResolveInput<'_>) -> ResolveResult,
) -> String {
    let mut candidates = Vec::new();
    let mut targets = Vec::new();
    let mut bindings = FileBindings::new();
    let mut modules = HashMap::new();
    for (file_id, (path, text, functions)) in project.iter().enumerate() {
        let file_id = file_id as i64;
        for function in *functions {
            let id = targets.len() as i64;
            let bare = function.rsplit('.').next().unwrap();
            // As the index has them: only in Rust a method is a `Function`.
            let kind = if function.contains('.') && !path.ends_with(".rs") {
                "Method"
            } else {
                "Function"
            };
            candidates.push(resolve_candidate_from_row(
                id,
                file_id,
                bare.to_string(),
                function.to_string(),
                kind.to_string(),
            ));
            targets.push(format!("{path}:{function}"));
        }
        if let Some(found) = extract_file_bindings(Path::new(path), text).unwrap() {
            bindings.insert(file_id, bindings_to_map(&found));
        }
        if let Some(module) = derive_module_path(path, None) {
            modules.insert(file_id, module);
        }
    }
    let ids: Vec<(i64, &str)> = project
        .iter()
        .enumerate()
        .map(|(id, file)| (id as i64, file.0))
        .collect();
    let index = ImportIndex::with_manifests(ids.iter().copied(), |path| {
        project
            .iter()
            .find(|file| file.0 == path)
            .map(|file| file.1.to_string())
    });
    let files = file_facts(ids.iter().copied());
    let (by_bare, by_qualified) = build_resolve_maps(candidates);
    let caller_file_id = project.iter().position(|f| f.0 == caller).unwrap() as i64;
    let empty = HashMap::new();
    let result = resolve(ResolveInput {
        callee_name: name,
        caller_file_id,
        candidates_by_bare_name: &by_bare,
        candidates_by_qualified: &by_qualified,
        caller_module_path: modules.get(&caller_file_id).map(String::as_str),
        caller_bindings: bindings.get(&caller_file_id).unwrap_or(&empty),
        module_path_by_file: &modules,
        rust_method_call: None,
        files: &files,
        imports: Some(Imports {
            index: &index,
            bindings: &bindings,
        }),
        reach: None,
    });
    match result.callee_symbol_id {
        Some(id) => targets[id as usize].clone(),
        None => result.status.as_str().to_string(),
    }
}

#[test]
fn a_plain_call_goes_to_the_function_the_import_names() {
    let project: &[File] = &[
        MANIFEST,
        ("src/a.rs", "", &["load", "Store.load"]),
        ("src/b.rs", "", &["load"]),
        ("src/top.rs", "use crate::a::load;", &[]),
        ("src/renamed.rs", "use crate::b::load as fetch;", &[]),
        ("src/a/child.rs", "use super::load;", &[]),
        ("src/listed.rs", "use crate::{b::{self, load}};", &[]),
    ];
    assert_eq!(call(project, "src/top.rs", "load"), "src/a.rs:load");
    assert_eq!(call(project, "src/renamed.rs", "fetch"), "src/b.rs:load");
    assert_eq!(call(project, "src/a/child.rs", "load"), "src/a.rs:load");
    assert_eq!(call(project, "src/listed.rs", "load"), "src/b.rs:load");
}

#[test]
fn crate_in_a_test_program_is_the_program() {
    let project: &[File] = &[
        MANIFEST,
        ("src/common.rs", "", &["setup"]),
        ("tests/all/main.rs", "mod common;", &[]),
        ("tests/all/common/mod.rs", "", &["setup"]),
        ("tests/all/a.rs", "use crate::common::setup;", &[]),
        ("tests/one.rs", "mod common;\nuse common::setup;", &[]),
        ("tests/common/mod.rs", "", &["setup"]),
    ];
    assert_eq!(
        call(project, "tests/all/a.rs", "setup"),
        "tests/all/common/mod.rs:setup"
    );
    assert_eq!(
        call(project, "tests/one.rs", "setup"),
        "tests/common/mod.rs:setup"
    );
}

#[test]
fn a_re_export_is_followed_or_the_index_decides() {
    let project: &[File] = &[
        MANIFEST,
        (
            "src/common/mod.rs",
            "pub use git::*;\npub use crate::other::named;",
            &[],
        ),
        ("src/common/git.rs", "", &["commit", "twice"]),
        ("src/common/more.rs", "", &["twice"]),
        ("src/other.rs", "", &["commit", "named", "lonely", "far"]),
        ("src/third.rs", "", &["named", "far"]),
        (
            "src/top.rs",
            "use crate::common::{commit, twice, named, lonely, far};",
            &[],
        ),
    ];
    let from_top = |name| call(project, "src/top.rs", name);
    // The only one below the named module.
    assert_eq!(from_top("commit"), "src/common/git.rs:commit");
    assert_eq!(from_top("twice"), "AMBIGUOUS");
    // The `pub use` that names it.
    assert_eq!(from_top("named"), "src/other.rs:named");
    // The only function of its name.
    assert_eq!(from_top("lonely"), "src/other.rs:lonely");
    assert_eq!(from_top("far"), "AMBIGUOUS");
}

#[test]
fn an_import_from_another_crate_binds_to_nothing_here() {
    let project: &[File] = &[
        MANIFEST,
        ("src/lib.rs", "pub use outside::passed;", &["own"]),
        ("src/local.rs", "", &["save", "passed", "read", "own"]),
        ("src/std_user.rs", "use std::fs::read;", &[]),
        (
            "src/main.rs",
            "use outside::save;\nuse my_app::own;\nuse my_app::passed;",
            &[],
        ),
        ("tests/t.rs", "use my_app::own;", &[]),
        ("src/unknown.rs", "use mystery::save;", &[]),
    ];
    assert_eq!(call(project, "src/std_user.rs", "read"), "UNRESOLVED");
    assert_eq!(call(project, "src/main.rs", "save"), "UNRESOLVED");
    assert_eq!(call(project, "src/main.rs", "passed"), "UNRESOLVED");
    assert_eq!(call(project, "src/main.rs", "own"), "src/lib.rs:own");
    assert_eq!(call(project, "tests/t.rs", "own"), "src/lib.rs:own");
    // Neither a dependency nor a module: as before.
    assert_eq!(call(project, "src/unknown.rs", "save"), "src/local.rs:save");
}

#[test]
fn a_member_of_the_workspace_is_not_another_crate() {
    let project: &[File] = &[
        (
            "Cargo.toml",
            "[workspace]\nmembers = [\"crates/*\"]\n\
             [workspace.dependencies]\nshared = { path = \"crates/shared\" }\n\
             [package]\nname = \"app\"\n[dependencies]\nshared.workspace = true\n",
            &[],
        ),
        (
            "crates/shared/Cargo.toml",
            "[package]\nname = \"shared\"\n",
            &[],
        ),
        ("crates/shared/src/db.rs", "", &["open"]),
        ("crates/shared/src/lib.rs", "pub mod db;", &[]),
        ("crates/shared/tests/t.rs", "use shared::db::open;", &[]),
        ("src/db.rs", "", &["open"]),
        ("src/top.rs", "use shared::db::open;", &[]),
    ];
    for caller in ["src/top.rs", "crates/shared/tests/t.rs"] {
        assert_eq!(
            call(project, caller, "open"),
            "crates/shared/src/db.rs:open"
        );
    }
}

#[test]
fn another_reading_of_the_name_keeps_the_old_answer() {
    let project: &[File] = &[
        MANIFEST,
        ("src/a.rs", "", &["load"]),
        ("src/b.rs", "", &["load"]),
        // Its own function and an import in an inline module.
        ("src/own.rs", "mod tests { use crate::a::load; }", &["load"]),
        (
            "src/twice.rs",
            "fn x() { use crate::a::load; }\nfn y() { use crate::b::load; }",
            &[],
        ),
        ("src/glob.rs", "use crate::a::*;", &[]),
        // Two different paths, although both mean the same here.
        (
            "src/inline.rs",
            "use crate::b::load;\nmod t { use super::load; }",
            &[],
        ),
    ];
    assert_eq!(call(project, "src/own.rs", "load"), "src/own.rs:load");
    assert_eq!(call(project, "src/twice.rs", "load"), "AMBIGUOUS");
    assert_eq!(call(project, "src/glob.rs", "load"), "AMBIGUOUS");
    assert_eq!(call(project, "src/inline.rs", "load"), "AMBIGUOUS");
}

#[test]
fn a_relative_script_import_names_the_file() {
    let project: &[File] = &[
        ("web/a.ts", "", &["load", "save"]),
        ("web/b.ts", "", &["load", "save", "send"]),
        ("web/lib/index.ts", "", &[]),
        ("web/lib/io.ts", "", &["send"]),
        (
            "web/top.ts",
            "import { load } from './a';\nimport { save as store } from './b.js';\n\
             import { send } from './lib';",
            &[],
        ),
        ("web/package.ts", "import { load } from 'a';", &[]),
    ];
    assert_eq!(call(project, "web/top.ts", "load"), "web/a.ts:load");
    assert_eq!(call(project, "web/top.ts", "store"), "web/b.ts:save");
    assert_eq!(call(project, "web/top.ts", "send"), "web/lib/io.ts:send");
    assert_eq!(call(project, "web/package.ts", "load"), "AMBIGUOUS");
}

#[test]
fn a_relative_script_import_means_one_file() {
    const LOAD: &[&str] = &["load"];
    // The caller, what it imports, the files that have a `load`, the one meant.
    for (caller, module, files, expected) in [
        ("a.ts", "./x", &["x.ts", "x.mts", "x.js"][..], "x.ts"),
        ("a.ts", "./x", &["x/index.ts", "x.js"], "x.js"),
        ("a.ts", "./x", &["x/index.js", "x/index.ts"], "x/index.ts"),
        ("a.ts", "./x.js", &["x.js", "x.ts", "x.mts"], "x.ts"),
        ("a.tsx", "./x.js", &["x.js", "x.mts"], "x.js"),
        ("a.mts", "./x.mjs", &["x.mjs", "x.mts", "x.ts"], "x.mts"),
        ("a.ts", "./x.mjs", &["x.mjs", "x.ts", "x.cts"], "x.mjs"),
        ("a.cts", "./x.cjs", &["x.cjs", "x.cts"], "x.cts"),
        ("a.mts", "./x", &["x.mjs", "x.mts"], "x.mts"),
        ("a.tsx", "./x.jsx", &["x.jsx", "x.ts", "x.tsx"], "x.tsx"),
        ("a.mjs", "./x.mjs", &["x.mjs", "x.mts"], "x.mjs"),
        ("a.js", "./x.js", &["x.ts", "x.js"], "x.js"),
        ("a.js", "./x.js", &["x.ts", "y.js"], "x.ts"),
        ("a.ts", "./x.ts", &["x.js", "x.ts"], "x.ts"),
        ("a.ts", "./x.test", &["x.ts", "x.test.ts"], "x.test.ts"),
        ("x/a.ts", "./", &["x.ts", "x/index.ts"], "x/index.ts"),
        ("x/a.ts", ".", &["x.ts", "x/index.ts"], "x/index.ts"),
        ("x/y/a.ts", "..", &["x.ts", "x/index.ts"], "x/index.ts"),
    ] {
        let import: &'static str = format!("import {{ load }} from '{module}';").leak();
        let mut project: Vec<File> = files.iter().map(|path| (*path, "", LOAD)).collect();
        project.push((caller, import, &[]));
        assert_eq!(
            call(&project, caller, "load"),
            format!("{expected}:load"),
            "{caller} {module} {files:?}"
        );
    }
}

/// 0788: an alias of a `tsconfig`, a module of Node, a default import and names
/// that no import explains.
#[test]
fn a_script_import_that_is_not_relative_is_followed_by_its_end() {
    let project: &[File] = &[
        ("apps/a/src/lib/api/user.ts", "", &["load", "save"]),
        ("apps/a/src/lib/mock/user.ts", "", &["load", "save"]),
        ("apps/b/src/lib/api/user.ts", "", &["load"]),
        ("apps/a/src/ui/index.ts", "", &[]),
        ("apps/a/src/ui/draw.ts", "", &["draw"]),
        ("apps/b/src/draw.ts", "", &["draw"]),
        (
            "apps/a/src/tools.ts",
            "",
            &["relative", "assert", "inspect", "only"],
        ),
        ("apps/a/src/util.ts", "", &["format", "inspect"]),
        ("apps/a/src/tools.test.ts", "", &["get", "only_in_test"]),
        (
            "apps/a/src/page.ts",
            "import { load, save as store } from '@/lib/api/user';\n\
             import { load as fake } from '@/lib/mock/user.js';\n\
             import { draw } from '@/ui';\nimport { only } from '@acme/other';",
            &[],
        ),
        (
            "apps/b/src/page.ts",
            "import { load } from '@/lib/api/user';",
            &[],
        ),
        (
            "apps/c/src/page.ts",
            "import { load } from '@/lib/api/user';",
            &[],
        ),
        (
            "apps/a/src/node.mjs",
            "import { relative } from 'node:path';\nimport assert from 'assert';\n\
             import { format } from 'util';\nimport { inspect } from 'node:util';",
            &[],
        ),
        (
            "apps/a/src/default.ts",
            "import draw from './ui/draw';",
            &[],
        ),
        ("apps/a/src/none.ts", "", &[]),
        ("apps/a/src/none.test.ts", "", &[]),
    ];
    for (caller, name, expected) in [
        (
            "apps/a/src/page.ts",
            "load",
            "apps/a/src/lib/api/user.ts:load",
        ),
        (
            "apps/a/src/page.ts",
            "store",
            "apps/a/src/lib/api/user.ts:save",
        ),
        (
            "apps/a/src/page.ts",
            "fake",
            "apps/a/src/lib/mock/user.ts:load",
        ),
        ("apps/a/src/page.ts", "draw", "apps/a/src/ui/draw.ts:draw"),
        // No file, folder or `package.json` of the project has this name.
        ("apps/a/src/page.ts", "only", "UNRESOLVED"),
        (
            "apps/b/src/page.ts",
            "load",
            "apps/b/src/lib/api/user.ts:load",
        ),
        ("apps/c/src/page.ts", "load", "AMBIGUOUS"),
        ("apps/a/src/node.mjs", "relative", "UNRESOLVED"),
        ("apps/a/src/node.mjs", "assert", "UNRESOLVED"),
        ("apps/a/src/node.mjs", "format", "UNRESOLVED"),
        ("apps/a/src/node.mjs", "inspect", "UNRESOLVED"),
        (
            "apps/a/src/default.ts",
            "draw",
            "apps/a/src/ui/draw.ts:draw",
        ),
        // Without an import: the only one of the name, but not one of a test.
        ("apps/a/src/none.ts", "only", "apps/a/src/tools.ts:only"),
        ("apps/a/src/none.ts", "get", "UNRESOLVED"),
        (
            "apps/a/src/none.test.ts",
            "get",
            "apps/a/src/tools.test.ts:get",
        ),
    ] {
        assert_eq!(call(project, caller, name), expected, "{caller} {name}");
    }
}

/// Two apps: one has the module as a file, the other as a folder.
#[test]
fn the_nearest_one_is_meant_whether_file_or_folder() {
    let own = "import { load } from '@/lib/api';";
    let project: &[File] = &[
        ("apps/web/src/lib/api/index.ts", "", &["load"]),
        ("apps/admin/src/lib/api.ts", "", &["load"]),
        ("apps/both/src/lib/api.ts", "", &["load"]),
        ("apps/both/src/lib/api/more.ts", "", &["load"]),
        ("apps/web/src/page.ts", own, &[]),
        ("apps/admin/src/page.ts", own, &[]),
        ("apps/both/src/page.ts", own, &[]),
        ("apps/other/src/page.ts", own, &[]),
    ];
    for (caller, expected) in [
        ("apps/web/src/page.ts", "apps/web/src/lib/api/index.ts:load"),
        ("apps/admin/src/page.ts", "apps/admin/src/lib/api.ts:load"),
        ("apps/both/src/page.ts", "apps/both/src/lib/api.ts:load"),
        ("apps/other/src/page.ts", "AMBIGUOUS"),
    ] {
        assert_eq!(call(project, caller, "load"), expected, "{caller}");
        assert_eq!(tag(project, caller, "load"), expected, "{caller}");
    }
}

/// A folder deeper in the program can have the same path as the alias.
#[test]
fn an_alias_stands_for_the_source_folder_and_not_for_a_feature() {
    let project: &[File] = &[
        ("src/utils/index.ts", "", &["price"]),
        ("src/cart/utils/index.ts", "", &["price"]),
        ("src/ui/Row.tsx", "", &["Row"]),
        ("src/cart/ui/Row.tsx", "", &["Row"]),
        ("web/ui/Tab.tsx", "", &["Tab"]),
        ("web/app/ui/Tab.tsx", "", &["Tab"]),
        ("web/app/only.ts", "", &["only"]),
        (
            "src/cart/page.tsx",
            "import { price } from '@/utils';\nimport { Row } from '@/ui/Row';",
            &[],
        ),
        (
            "web/app/page.tsx",
            "import { Tab } from '@/ui/Tab';\nimport { only } from '@/only';",
            &[],
        ),
        ("test/page.test.ts", "import { price } from '@/utils';", &[]),
        // The folder `packages` is no source folder of `admin`.
        ("packages/ui/src/Button.tsx", "", &["Button"]),
        ("packages/web/src/ui/Button.tsx", "", &["Button"]),
        (
            "packages/admin/src/page.tsx",
            "import { Button } from '@/ui';\nimport { Card } from '@/kit/Card';",
            &[],
        ),
        // `@/` can also stand for the folder that `src` is in.
        ("packages/admin/kit/Card.tsx", "", &["Card"]),
        ("packages/web/kit/Card.tsx", "", &["Card"]),
        ("src/fs/promises.tsx", "", &["Read"]),
        ("src/read.tsx", "import Read from 'fs/promises';", &[]),
    ];
    for (caller, name, expected) in [
        ("src/cart/page.tsx", "price", "src/utils/index.ts:price"),
        ("src/cart/page.tsx", "Row", "src/ui/Row.tsx:Row"),
        // Without `src` either folder can be meant.
        ("web/app/page.tsx", "Tab", "AMBIGUOUS"),
        ("web/app/page.tsx", "only", "web/app/only.ts:only"),
        ("test/page.test.ts", "price", "src/utils/index.ts:price"),
        ("packages/admin/src/page.tsx", "Button", "AMBIGUOUS"),
        (
            "packages/admin/src/page.tsx",
            "Card",
            "packages/admin/kit/Card.tsx:Card",
        ),
        ("src/read.tsx", "Read", "UNRESOLVED"),
    ] {
        assert_eq!(call(project, caller, name), expected, "{caller} {name}");
        assert_eq!(tag(project, caller, name), expected, "{caller} {name}");
    }
}

/// The project of a file is the folder with its `package.json` or `tsconfig.json`.
#[test]
fn an_alias_stays_in_the_project_of_the_caller() {
    let own = "import { Row } from '@/ui';";
    let base: Vec<File> = vec![
        ("package.json", "{}", &[]),
        ("packages/ui/package.json", "{}", &[]),
        ("packages/ui/src/Row.tsx", "", &["Row"]),
        ("packages/web/package.json", "{}", &[]),
        ("packages/web/src/ui/Row.tsx", "", &["Row"]),
        ("packages/admin/package.json", "{}", &[]),
    ];
    let callers = [
        "packages/admin/src/page.tsx",
        "packages/admin/src/cart/page.tsx",
        "packages/admin/tests/page.test.tsx",
        "packages/admin/app/page.tsx",
    ];
    // Where the caller's project has it, and whether that is found.
    for (file, linked) in [
        (None, false),
        (Some("packages/admin/src/ui/Row.tsx"), true),
        (Some("packages/admin/src/ui.tsx"), true),
        (Some("packages/admin/ui/Row.tsx"), true),
        (Some("packages/admin/lib/ui/Row.tsx"), true),
        (Some("packages/zoo/src/ui/Row.tsx"), false),
        (Some("ui/Row.tsx"), false),
    ] {
        for caller in callers {
            for tests_config in [false, true] {
                let mut project = base.clone();
                project.push((caller, own, &[]));
                if tests_config {
                    project.push(("packages/admin/tests/tsconfig.json", "{}", &[]));
                    project.push(("packages/admin/src/cart/package.json", "{}", &[]));
                }
                project.extend(file.map(|file| (file, "", &["Row"][..])));
                let expected = match file {
                    Some(file) if linked => format!("{file}:Row"),
                    _ => "AMBIGUOUS".to_string(),
                };
                assert_eq!(call(&project, caller, "Row"), expected, "{caller} {file:?}");
                assert_eq!(tag(&project, caller, "Row"), expected, "{caller} {file:?}");
            }
        }
    }
}

/// Without `@/` nothing says which folder is meant.
#[test]
fn a_file_goes_before_a_folder_only_beside_it() {
    let project: &[File] = &[
        ("apps/a/src/ui/Row.tsx", "", &["Row"]),
        ("apps/b/src/ui/Row/index.tsx", "", &["Row"]),
        ("apps/b/src/page.tsx", "import { Row } from 'ui/Row';", &[]),
    ];
    assert_eq!(call(project, "apps/b/src/page.tsx", "Row"), "AMBIGUOUS");
}

#[test]
fn a_file_of_the_tests_is_no_target_of_other_code() {
    for helper in ["__tests__/helpers.ts", "spec/support/a.ts", "src/a.test.ts"] {
        let project: [File; 2] = [(helper, "", &["get"]), ("src/page.ts", "", &[])];
        assert_eq!(
            call(&project, "src/page.ts", "get"),
            "UNRESOLVED",
            "{helper}"
        );
    }
}

/// Each call of a script as the builder of the graph links it.
#[test]
fn a_call_of_an_expression_goes_to_a_method_or_the_module_loaded_there() {
    let project = |text: &'static str| -> Vec<File> {
        vec![
            ("src/fmt.js", "", &["form", "count", "Page.count"]),
            ("src/other.js", "", &["form", "join"]),
            ("src/log.js", "", &["Logger.info"]),
            ("src/more.js", "", &["Other.info"]),
            ("src/page.js", text, &[]),
        ]
    };
    for (text, expected) in [
        ("require('./fmt').form(1);", "src/fmt.js:form"),
        ("(await import('./fmt.js')).form(1);", "src/fmt.js:form"),
        ("(await import(\"./other\"))?.form(1);", "src/other.js:form"),
        ("require('./fmt').join();", "UNRESOLVED"),
        ("require('./log').info('a');", "src/log.js:Logger.info"),
        ("require('./fmt').info('a');", "UNRESOLVED"),
        ("require('node:path').join('a');", "UNRESOLVED"),
        ("require(name).join();", "UNRESOLVED"),
        ("pages[0].count();", "src/fmt.js:Page.count"),
        // The name alone says nothing of what a call gives (0907).
        ("page.locator('a').count();", "UNRESOLVED"),
        ("page.locator('a').form();", "UNRESOLVED"),
    ] {
        let path = Path::new("src/page.js");
        let calls = crate::index::languages::extract_calls(path, text, &[]).unwrap();
        // The outermost call comes first.
        let edge = &calls[0];
        let found = answer(&project(text), "src/page.js", &edge.callee_name, |input| {
            crate::index::call_graph::resolve_edge(edge, input)
        });
        assert_eq!(found, expected, "{text}");
    }
}

#[test]
fn a_python_from_import_names_the_module() {
    let project: &[File] = &[
        ("pkg/a.py", "", &["load"]),
        ("pkg/b.py", "", &["load"]),
        ("pkg/sub/c.py", "from ..b import load as fetch", &[]),
        ("pkg/top.py", "from a import load", &[]),
        ("app.py", "from pkg.b import load", &[]),
        ("other.py", "from elsewhere import load", &[]),
    ];
    assert_eq!(call(project, "pkg/sub/c.py", "fetch"), "pkg/b.py:load");
    assert_eq!(call(project, "pkg/top.py", "load"), "pkg/a.py:load");
    assert_eq!(call(project, "app.py", "load"), "pkg/b.py:load");
    // No file has the module path `elsewhere`.
    assert_eq!(call(project, "other.py", "load"), "UNRESOLVED");
}

#[test]
fn a_python_package_is_taken_over_a_module_of_its_name() {
    let project: &[File] = &[
        ("pkg/__init__.py", "", &["load"]),
        ("pkg.py", "", &["load"]),
        ("app.py", "from pkg import load", &[]),
    ];
    assert_eq!(call(project, "app.py", "load"), "pkg/__init__.py:load");
}

#[test]
fn a_tag_goes_only_to_what_the_file_declares_or_imports() {
    let project: &[File] = &[
        ("packages/acme/ui/Panel.tsx", "", &["Panel"]),
        ("__mocks__/next/link.js", "", &["Link"]),
        ("src/js.tsx", "import { Link } from '@/ui/Link.js';", &[]),
        ("src/ui/Link.tsx", "", &["Link", "Own"]),
        ("src/ui/index.ts", "", &[]),
        ("src/ui/button.tsx", "", &[]),
        (
            "src/other/Button.tsx",
            "",
            &["Button", "Card", "Title", "Table"],
        ),
        ("lib/ui/Link.tsx", "", &["LibLink"]),
        (
            "src/pkg.tsx",
            "import Link from 'next/link'; import { Button } from 'antd';",
            &[],
        ),
        (
            "src/rel.tsx",
            "import { Link } from './ui/Link'; import { Button } from './ui/button';",
            &[],
        ),
        (
            "src/barrel.tsx",
            "import { Link as L } from './ui'; import { Own } from '@/ui';",
            &[],
        ),
        (
            "src/alias.tsx",
            "import Link from '@/ui/Link'; import { Card } from '@other/Button'; \
          import { Table } from 'other/Button'; import { Own } from '~/ui/Nope';",
            &[],
        ),
        (
            "src/own.tsx",
            "import { Link } from './ui/Link';",
            &["Link"],
        ),
        ("src/none.tsx", "const Title = styled.h1``;", &[]),
        (
            "src/scoped.tsx",
            "import { Button } from '@acme/Button'; import { Panel } from '@acme/ui';",
            &[],
        ),
    ];
    let cases = [
        // A package, and a value that the index does not hold.
        ("src/pkg.tsx", "Link", "UNRESOLVED"),
        ("src/pkg.tsx", "Button", "UNRESOLVED"),
        ("src/scoped.tsx", "Button", "UNRESOLVED"),
        ("src/rel.tsx", "Button", "UNRESOLVED"),
        ("src/none.tsx", "Title", "UNRESOLVED"),
        ("src/rel.tsx", "Link", "src/ui/Link.tsx:Link"),
        ("src/barrel.tsx", "L", "src/ui/Link.tsx:Link"),
        ("src/barrel.tsx", "Own", "src/ui/Link.tsx:Own"),
        ("src/alias.tsx", "Link", "src/ui/Link.tsx:Link"),
        ("src/alias.tsx", "Card", "src/other/Button.tsx:Card"),
        ("src/alias.tsx", "Table", "src/other/Button.tsx:Table"),
        ("src/alias.tsx", "Own", "UNRESOLVED"),
        ("src/js.tsx", "Link", "src/ui/Link.tsx:Link"),
        // A package of the same repository links when its files lie so.
        (
            "src/scoped.tsx",
            "Panel",
            "packages/acme/ui/Panel.tsx:Panel",
        ),
        ("src/own.tsx", "Link", "src/own.tsx:Link"),
    ];
    for (caller, name, expected) in cases {
        assert_eq!(tag(project, caller, name), expected, "{caller}: {name}");
    }
}

#[test]
fn the_manifest_digest_is_of_what_is_resolved_with() {
    let files = ["crates/app/src/lib.rs", "crates/kit/src/lib.rs", "web/a.ts"].map(String::from);
    let base = [
        (
            "Cargo.toml",
            "[workspace]\n[workspace.dependencies]\nkit = { path = \"crates/kit\" }\n",
        ),
        (
            "crates/app/Cargo.toml",
            "[package]\nname = \"app\"\nversion = \"1.0.0\"\n\
             [dependencies]\nkit = { workspace = true }\nserde = \"1\"\n",
        ),
        (
            "crates/kit/Cargo.toml",
            "[package]\nname = \"kit\"\n[lib]\nname = \"kit_lib\"\n",
        ),
        ("web/package.json", r#"{"name":"web","version":"1.0.0"}"#),
    ];
    // `path` gets `text`, or is gone without one.
    let digest = |path: &str, text: Option<&str>| {
        manifest_digest(&files, |asked| {
            if asked == path {
                return text.map(str::to_string);
            }
            let found = base.iter().find(|file| file.0 == asked);
            found.map(|file| file.1.to_string())
        })
        .unwrap()
    };
    let now = digest("", None);
    for _ in 0..8 {
        assert_eq!(digest("", None), now);
    }
    let text = |path: &str| base.iter().find(|file| file.0 == path).unwrap().1;
    for (path, from, to) in [
        ("crates/app/Cargo.toml", "1.0.0", "2.0.0"),
        ("crates/app/Cargo.toml", "serde = \"1\"", "serde = \"2\""),
        ("web/package.json", "1.0.0", "2.0.0"),
    ] {
        let edited = text(path).replace(from, to);
        assert_eq!(digest(path, Some(&edited)), now, "{path}: {to}");
    }
    for (path, from, to) in [
        ("Cargo.toml", "crates/kit", "crates/other"),
        ("crates/app/Cargo.toml", "name = \"app\"", "name = \"tool\""),
        ("crates/app/Cargo.toml", "serde", "other"),
        ("crates/kit/Cargo.toml", "kit_lib", "renamed"),
        (
            "crates/kit/Cargo.toml",
            "[lib]\n",
            "[lib]\npath = \"lib/a.rs\"\n",
        ),
        ("web/package.json", "\"web\"", "\"site\""),
    ] {
        let edited = text(path).replace(from, to);
        assert_ne!(digest(path, Some(&edited)), now, "{path}: {to}");
    }
    // Removed, added, and the files that only mark a project.
    for (path, _) in base {
        assert_ne!(digest(path, None), now, "{path}");
    }
    for path in [
        "crates/Cargo.toml",
        "web/tsconfig.json",
        "tsconfig.json",
        "jsconfig.json",
    ] {
        let added = digest(path, Some("[package]\nname = \"new\"\n"));
        // `web` is a project by its `package.json` already.
        assert_eq!(added == now, path == "web/tsconfig.json", "{path}");
    }
}
