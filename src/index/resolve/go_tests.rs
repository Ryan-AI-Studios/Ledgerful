use super::*;
use crate::index::resolve::{Imports, build_resolve_maps, file_facts, resolve_candidate_from_row};
use std::path::Path;

/// A file: its path, its text, and the functions it declares. `Type.name` is a
/// method.
type File<'f> = (&'f str, &'f str, &'f [&'f str]);

const MODULE: File = ("go.mod", "module ex.com/m // the app\n\ngo 1.22\n", &[]);

/// The target of each call of `caller`, in the order of the text: a
/// `path:function`, or `AMBIGUOUS` or `UNRESOLVED` with the stored name.
fn targets(project: &[File], caller: &str) -> Vec<String> {
    let mut candidates = Vec::new();
    let mut names = Vec::new();
    for (file_id, (path, _, functions)) in project.iter().enumerate() {
        for function in *functions {
            let id = names.len() as i64;
            let bare = function.rsplit('.').next().unwrap();
            let kind = if function.contains('.') {
                "Method"
            } else {
                "Function"
            };
            candidates.push(resolve_candidate_from_row(
                id,
                file_id as i64,
                bare.to_string(),
                function.to_string(),
                kind.to_string(),
            ));
            names.push(format!("{path}:{function}"));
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
    let caller_file_id = project.iter().position(|f| f.0 == caller).unwrap();
    let text = project[caller_file_id].1;
    let mut calls = crate::index::languages::extract_calls(Path::new(caller), text, &[]).unwrap();
    calls.sort_by_key(|call| call.at);
    let empty = HashMap::new();
    let modules = HashMap::new();
    let bindings = HashMap::new();
    calls
        .iter()
        .filter(|call| call.call_kind != CallKind::Dynamic)
        .map(|call| {
            let input = ResolveInput {
                callee_name: &call.callee_name,
                caller_file_id: caller_file_id as i64,
                candidates_by_bare_name: &by_bare,
                candidates_by_qualified: &by_qualified,
                caller_module_path: None,
                caller_bindings: &empty,
                module_path_by_file: &modules,
                rust_method_call: None,
                files: &files,
                imports: Some(Imports {
                    index: &index,
                    bindings: &bindings,
                }),
                reach: None,
            };
            let found = resolve_go(&input, call, true).unwrap();
            match found.callee_symbol_id {
                Some(id) => names[id as usize].clone(),
                None => format!(
                    "{} {}",
                    found.status.as_str(),
                    found.unresolved_callee.unwrap_or_default()
                ),
            }
        })
        .collect()
}

#[test]
fn a_package_call_follows_the_import_to_its_folder() {
    let main = r#"package main
import (
    "fmt"
    "ex.com/m/cart"
    "ex.com/m/my-util"
    r "ex.com/m/redis/v8"
    "ex.com/m/os"
    "ex.com/m/gone"
)
func main() {
    cart.New()
    helpers.Trim()
    r.Open()
    os.Args()
    cart.Item()
    cart.OnlyInTests()
    cart.Save()
    gone.New()
    fmt.Println()
    cart.Map[int]()
}
"#;
    let project: &[File] = &[
        MODULE,
        ("main.go", main, &[]),
        (
            "cart/cart.go",
            "// Package cart.\n/* x */\npackage cart\n",
            &["New", "Map", "Store.Save"],
        ),
        ("cart/cart_test.go", "package cart_test\n", &["OnlyInTests"]),
        ("my-util/u.go", "package helpers\n", &["Trim"]),
        ("redis/v8/r.go", "package redis\n", &["Open"]),
        ("os/a_linux.go", "package os\n", &["Args"]),
        ("os/a_windows.go", "package os\n", &["Args"]),
        ("other/fmt.go", "package other\n", &["Println"]),
    ];
    assert_eq!(
        targets(project, "main.go"),
        [
            "cart/cart.go:New",
            "my-util/u.go:Trim",
            "redis/v8/r.go:Open",
            "AMBIGUOUS os.Args",
            "UNRESOLVED cart.Item",
            "UNRESOLVED cart.OnlyInTests",
            "UNRESOLVED cart.Save",
            "UNRESOLVED gone.New",
            "UNRESOLVED fmt.Println",
            "cart/cart.go:Map",
        ]
    );
}

#[test]
fn the_longest_module_path_wins() {
    let main = r#"package main
import (
    "ex.com/m/tools/gen"
    "ex.com/m/nested/x"
    "ex.com/other/api"
)
func main() {
    gen.Run()
    x.Run()
    api.Run()
}
"#;
    let project: &[File] = &[
        MODULE,
        ("main.go", main, &[]),
        ("tools/go.mod", "module ex.com/m/tools\n", &[]),
        ("tools/gen/gen.go", "package gen\n", &["Run"]),
        // A module of its own is no part of `ex.com/m`.
        ("nested/go.mod", "module ex.com/elsewhere\n", &[]),
        ("nested/x/x.go", "package x\n", &["Run"]),
        ("svc/go.mod", "module \"ex.com/other\"\n", &[]),
        ("svc/api/api.go", "package api\n", &["Run"]),
    ];
    assert_eq!(
        targets(project, "main.go"),
        [
            "tools/gen/gen.go:Run",
            "UNRESOLVED x.Run",
            "svc/api/api.go:Run",
        ]
    );
}

#[test]
fn a_local_name_hides_the_import() {
    let main = r#"package main
import "ex.com/m/config"
func main() {
    config := config.Load()
    config.Get()
}
func other(config Loader) {
    config.Get()
}
"#;
    let project: &[File] = &[
        MODULE,
        ("main.go", main, &[]),
        ("config/c.go", "package config\n", &["Load", "Get"]),
    ];
    // `Get` of a value is a method call, and there is no method `Get`.
    assert_eq!(
        targets(project, "main.go"),
        ["config/c.go:Load", "UNRESOLVED Get", "UNRESOLVED Get"]
    );
}

#[test]
fn a_plain_call_stays_in_its_folder() {
    let main = r#"package main
import . "ex.com/m/dot"
func main() {
    here()
    there()
    len()
    close()
    Shared()
    hidden()
    fixture()
    helper := func() {}
    helper()
}
"#;
    let project: &[File] = &[
        MODULE,
        ("app/main.go", main, &[]),
        ("app/b.go", "package main\n", &["here", "T.len", "helper"]),
        ("app/b_test.go", "package main\n", &["fixture"]),
        ("lib/l.go", "package lib\n", &["there", "close"]),
        ("dot/d.go", "package dot\n", &["Shared", "hidden"]),
    ];
    assert_eq!(
        targets(project, "app/main.go"),
        [
            "app/b.go:here",
            "UNRESOLVED there",
            "UNRESOLVED len",
            "UNRESOLVED close",
            "dot/d.go:Shared",
            "UNRESOLVED hidden",
            "UNRESOLVED fixture",
        ]
    );
}

#[test]
fn a_method_call_takes_methods_and_a_small_name_only_of_the_folder() {
    let main = r#"package main
func run(v T) {
    v.near()
    v.far()
    v.Far()
    v.Plain()
    a.b().near()
}
"#;
    let project: &[File] = &[
        MODULE,
        ("app/main.go", main, &[]),
        ("app/b.go", "package main\n", &["T.near"]),
        ("lib/l.go", "package lib\n", &["U.far", "U.Far", "Plain"]),
    ];
    assert_eq!(
        targets(project, "app/main.go"),
        [
            "app/b.go:T.near",
            "UNRESOLVED far",
            "lib/l.go:U.Far",
            "UNRESOLVED Plain",
            "UNRESOLVED b",
            "app/b.go:T.near",
        ]
    );
}

#[test]
fn an_unknown_package_is_no_value_of_the_project() {
    let main = r#"package main
import (
    "os"
    "github.com/redis/go-redis/v9"
)
func main(v T) {
    redis.Open()
    client.Open()
    db.Open()
    other.Open()
    local.Open()
    T.Open(v)
    v.Open()
    held := v
    held.Open()
    error.Open()
}
"#;
    // `pool` stands only in front of a `.`, so no file declares it.
    let vars = "package main\ntype T struct{}\nvar (\n client T\n db, other = pool.Two()\n)\n";
    let project: &[File] = &[
        MODULE,
        ("app/main.go", main, &[]),
        ("app/vars.go", vars, &["T.Open"]),
        (
            "app/more.go",
            "package main\nvar local = embedded{T{}}\n",
            &[],
        ),
    ];
    let method = "app/vars.go:T.Open";
    assert_eq!(
        targets(project, "app/main.go"),
        [
            "UNRESOLVED redis.Open",
            method,
            method,
            method,
            method,
            method,
            method,
            method,
            method,
        ]
    );
}

#[test]
fn an_unsure_name_keeps_the_match_by_name() {
    let project = |imports: &str| {
        let main = format!("package main\nimport (\n{imports}\n)\nfunc f() {{ x.Open() }}\n");
        let lib: &[&str] = &["T.Open"];
        let files: &[File] = &[
            MODULE,
            ("app/main.go", &main, &[]),
            ("app/b.go", "package main\n", lib),
        ];
        targets(files, "app/main.go")
    };
    let kept = ["app/b.go:T.Open"];
    // The names of the standard library are known.
    assert_eq!(project("\"os\"\n\"net/http\""), kept);
    // A dot import can bring `x`.
    assert_eq!(project(". \"g.com/dot\"\n\"g.com/y\""), kept);
    // An alias says the name.
    assert_eq!(project("y \"g.com/y\""), kept);
    assert_eq!(project("\"g.com/y\""), ["UNRESOLVED x.Open"]);
}
