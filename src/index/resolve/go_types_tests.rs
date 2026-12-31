use crate::index::call_graph::CallKind;
use crate::index::languages::go::{extract_calls, extract_symbols};
use crate::index::resolve::{
    ImportIndex, Imports, ResolveInput, build_resolve_maps, file_facts, resolve_candidate_from_row,
    resolve_go,
};
use std::collections::HashMap;
use std::path::Path;

/// The path and the text of a file.
type File<'f> = (&'f str, &'f str);

const MODULE: File = ("go.mod", "module ex.com/m\n\ngo 1.22\n");

/// The target of each method call of the function `caller` of `file`, in the
/// order of the text: a `path:Type.name`, or `AMBIGUOUS` or `UNRESOLVED` with
/// the name.
fn targets(project: &[File], file: &str, caller: &str) -> Vec<String> {
    let mut candidates = Vec::new();
    let mut names = Vec::new();
    let mut metadata = Vec::new();
    for (file_id, (path, text)) in project.iter().enumerate() {
        if !path.ends_with(".go") {
            continue;
        }
        for symbol in extract_symbols(text).unwrap().unwrap() {
            let id = names.len() as i64;
            let qualified = symbol
                .qualified_name
                .clone()
                .unwrap_or_else(|| symbol.name.clone());
            names.push(format!("{path}:{qualified}"));
            metadata.push((id, serde_json::to_string(&symbol.metadata).unwrap()));
            candidates.push(resolve_candidate_from_row(
                id,
                file_id as i64,
                symbol.name.clone(),
                qualified,
                symbol.kind.as_str().to_string(),
            ));
        }
    }
    let ids: Vec<(i64, &str)> = project
        .iter()
        .enumerate()
        .map(|(id, file)| (id as i64, file.0))
        .collect();
    let mut index = ImportIndex::with_manifests(ids.iter().copied(), |path| {
        project
            .iter()
            .find(|file| file.0 == path)
            .map(|file| file.1.to_string())
    });
    index.read_go(metadata.iter().map(|(id, text)| (*id, Some(text.as_str()))));
    let files = file_facts(ids.iter().copied());
    let (by_bare, by_qualified) = build_resolve_maps(candidates);
    let caller_file_id = project.iter().position(|f| f.0 == file).unwrap();
    let text = project[caller_file_id].1;
    let mut calls = extract_calls(Path::new(file), text, &[]).unwrap();
    calls.sort_by_key(|call| call.at);
    let empty = HashMap::new();
    let modules = HashMap::new();
    let bindings = HashMap::new();
    calls
        .iter()
        .filter(|call| {
            call.caller_name == caller
                && call.call_kind == CallKind::MethodCall
                && !call.callee_name.contains('.')
        })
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

const STORE: File = (
    "store/store.go",
    r#"package store

type Repo struct{ Cache *Cache }

func (r *Repo) Get()   {}
func (r *Repo) Close() {}

type Cache struct{}

func (c *Cache) Get() {}

func Open() (*Repo, error) { return nil, nil }

var Default = &Cache{}
"#,
);

const TYPES: File = (
    "app/types.go",
    r#"package main

import "os"

type Base struct{}

func (Base) Hello()  {}
func (Base) Shared() {}

type Other struct{}

func (Other) Shared() {}

type Both struct {
	*Base
	Other
}

type Hidden struct {
	Base
	Hello func()
}

type Half struct {
	Base
	os.File
}

type Wrapped struct {
	w Base
	os.File
}

type Same Both

type Greeter interface{ Hello() }

type Talker interface {
	Greeter
	Talk()
}

type Named Greeter

type List []Base

type Index map[string]*Other

type Box[T Greeter] struct{ item T }

func (b *Box[T]) Item() T { return b.item }
func (b *Box[T]) Put(v T) { v.Hello() }

type Alias = Base

var global Other

var made, _ = Make()

func Make() (Other, error) { return Other{}, nil }
"#,
);

const MAIN: File = (
    "app/main.go",
    r#"package main

import (
	"os"

	db "ex.com/m/store"
	"github.com/x/redis"
)

func files(f *os.File)       { f.Close() }
func remote(r *redis.Client) { r.Get() }

func repos(r *db.Repo) {
	r.Get()
	r.Cache.Get()
	r.Nope()
}

func opened() {
	r, err := db.Open()
	r.Get()
	err.Error()
	db.Default.Get()
}

func locals() {
	var a Base
	b := &Other{}
	c := new(Base)
	d := (*Other)(nil)
	a.Hello()
	b.Shared()
	c.Shared()
	d.Shared()
}

func shadow(x *Base) {
	x.Shared()
	{
		x := Other{}
		x.Shared()
	}
	x.Shared()
}

func embedded(b Both, h Hidden, half Half, w Wrapped, s Same) {
	b.Hello()
	b.Shared()
	h.Hello()
	half.Hello()
	half.Close()
	w.w.Hello()
	s.Hello()
}

func interfaces(g Greeter, t Talker, n Named) {
	g.Hello()
	t.Hello()
	t.Talk()
	n.Hello()
}

func elements(l List, i Index, m map[string]Base, ch chan *Other, vs ...Base) {
	l[0].Hello()
	i["a"].Shared()
	for _, v := range m {
		v.Shared()
	}
	for k := range i {
		k.Len()
	}
	for v := range ch {
		v.Shared()
	}
	for _, v := range vs {
		v.Shared()
	}
	o, ok := i["a"]
	_ = ok
	o.Shared()
	w := <-ch
	w.Shared()
}

func switched(v any) {
	switch x := v.(type) {
	case *Base:
		x.Shared()
	case Other:
		x.Shared()
	case int, string:
		x.Shared()
	}
	y := v.(*Other)
	y.Shared()
}

func generics(b *Box[Base]) {
	v := b.Item()
	v.Hello()
	b.Put(Base{})
}

func results() {
	a, err := Make()
	a.Shared()
	err.Error()
	global.Shared()
	made.Shared()
}

func aliased(x Alias) {
	x.Shared()
	x.Talk()
}
"#,
);

const PROJECT: &[File] = &[MODULE, STORE, TYPES, MAIN];

const HELLO: &str = "app/types.go:Base.Hello";
const BASE: &str = "app/types.go:Base.Shared";
const OTHER: &str = "app/types.go:Other.Shared";
const GREETER: &str = "app/types.go:Greeter.Hello";
const GET: &str = "store/store.go:Repo.Get";
const CACHE: &str = "store/store.go:Cache.Get";

fn found(caller: &str) -> Vec<String> {
    targets(PROJECT, "app/main.go", caller)
}

#[test]
fn a_type_from_outside_reaches_no_method_of_the_project() {
    assert_eq!(found("files"), ["UNRESOLVED Close"]);
    assert_eq!(found("remote"), ["UNRESOLVED Get"]);
}

#[test]
fn fields_results_and_package_variables_are_followed() {
    assert_eq!(found("repos"), [GET, CACHE, "UNRESOLVED Nope"]);
    assert_eq!(found("opened"), [GET, "UNRESOLVED Error", CACHE]);
    assert_eq!(found("results"), [OTHER, "UNRESOLVED Error", OTHER, OTHER]);
}

#[test]
fn a_local_name_has_the_type_of_its_innermost_declaration() {
    assert_eq!(found("locals"), [HELLO, OTHER, BASE, OTHER]);
    assert_eq!(found("shadow"), [BASE, OTHER, BASE]);
}

#[test]
fn embedded_types_follow_the_rule_of_depth() {
    assert_eq!(
        found("embedded"),
        [
            HELLO,
            "AMBIGUOUS Shared",
            // A field hides the method below it.
            "UNRESOLVED Hello",
            // A type from outside stands beside `Base`.
            "UNRESOLVED Hello",
            "UNRESOLVED Close",
            HELLO,
            HELLO,
        ]
    );
}

#[test]
fn an_interface_has_its_own_methods_and_the_embedded_ones() {
    assert_eq!(
        found("interfaces"),
        [GREETER, GREETER, "app/types.go:Talker.Talk", GREETER]
    );
}

#[test]
fn elements_keys_and_type_switches_are_followed() {
    assert_eq!(
        found("elements"),
        [
            HELLO,
            OTHER,
            BASE,
            "UNRESOLVED Len",
            OTHER,
            BASE,
            OTHER,
            OTHER,
        ]
    );
    assert_eq!(found("switched"), [BASE, OTHER, "UNRESOLVED Shared", OTHER]);
}

#[test]
fn an_unknown_type_is_matched_by_name_and_an_interface_gives_way() {
    let put = "app/types.go:Box.Put";
    assert_eq!(found("generics"), ["app/types.go:Box.Item", HELLO, put]);
    assert_eq!(targets(PROJECT, "app/types.go", "Put"), [HELLO]);
    // An alias is its target, which has no `Talk`.
    assert_eq!(found("aliased"), [BASE, "UNRESOLVED Talk"]);
}

/// Two types have `Run` and `Stop`, so a call of an unknown type is
/// `AMBIGUOUS`, and one of a type from outside `UNRESOLVED`.
const ALIASES: File = (
    "app/alias.go",
    r#"package main

import (
    "os"

    db "ex.com/m/store"
    "github.com/x/redis"
)

type Real struct{}

func (Real) Run() {}

type Decoy struct{}

func (Decoy) Run()  {}
func (Decoy) Stop() {}

type Own = Real
type Twice = Own
type Loop = Pool
type Pool = Loop
type File = os.File
type Remote = redis.Client[int]
type List = []Real
type Same[T any] = T
type Stored = *db.Repo
type Store = Real

func (Store) Stop() {}

type (
    Grouped = Real
    Count int
)

type Embed struct{ Own }

func aliases(a Own, b Twice, c Loop, f *File, g Remote, l List) {
    a.Run()
    b.Run()
    c.Run()
    f.Run()
    g.Run()
    l[0].Run()
    l.Run()
}

func more(x Same[Real], s Stored, e Embed, gr Grouped) {
    x.Run()
    s.Get()
    e.Run()
    e.Own.Run()
    gr.Run()
}

func made() {
    Own{}.Run()
    new(Twice).Run()
    Own(Real{}).Run()
}

func stopped(r Real, s Store) {
    r.Stop()
    s.Stop()
    s.Run()
}
"#,
);

#[test]
fn an_alias_is_its_target() {
    let project: &[File] = &[MODULE, STORE, ALIASES];
    let found = |caller: &str| targets(project, "app/alias.go", caller);
    let run = "app/alias.go:Real.Run";
    assert_eq!(
        found("aliases"),
        [
            run,
            run,
            // A cycle.
            "AMBIGUOUS Run",
            "UNRESOLVED Run",
            "UNRESOLVED Run",
            run,
            // A slice has no method.
            "UNRESOLVED Run",
        ]
    );
    // A type parameter as target is unknown.
    assert_eq!(found("more"), ["AMBIGUOUS Run", GET, run, run, run]);
    assert_eq!(found("made"), [run, run, run]);
    // A method declared on an alias is one of the type.
    let stop = "app/alias.go:Store.Stop";
    assert_eq!(found("stopped"), [stop, stop, run]);
}

#[test]
fn the_variables_of_a_block_have_their_types() {
    let project: &[File] = &[
        MODULE,
        (
            "pkg/p.go",
            r#"package pkg

type Client struct{}

func (Client) Fetch() {}

type Conn struct{}

func (Conn) Fetch() {}

func Two() (Conn, Client) { return Conn{}, Client{} }

var (
    Default       Client
    Backup        = &Conn{}
    left, right   = Two()
    First, Second = Conn{}, Client{}
)

func own() {
    left.Fetch()
    right.Fetch()
}
"#,
        ),
        (
            "app/use.go",
            r#"package main

import "ex.com/m/pkg"

func grouped() {
    pkg.Default.Fetch()
    pkg.Backup.Fetch()
    pkg.First.Fetch()
    pkg.Second.Fetch()
}
"#,
        ),
    ];
    let client = "pkg/p.go:Client.Fetch";
    let conn = "pkg/p.go:Conn.Fetch";
    assert_eq!(
        targets(project, "app/use.go", "grouped"),
        [client, conn, conn, client]
    );
    assert_eq!(targets(project, "pkg/p.go", "own"), [conn, client]);
}

#[test]
fn test_types_and_dot_imports() {
    let project: &[File] = &[
        MODULE,
        TYPES,
        (
            "app/x_test.go",
            "package main\ntype Fake struct{}\nfunc (Fake) Hello() {}\n\
             func fromTest(f Fake) { f.Hello() }\n",
        ),
        (
            "app/dot.go",
            "package main\nimport . \"ex.com/m/dot\"\nfunc dotted(t Thing) { t.Work() }\n",
        ),
        (
            "dot/d.go",
            "package dot\ntype Thing struct{}\nfunc (Thing) Work() {}\n",
        ),
        (
            "lib/l.go",
            "package lib\ntype U struct{}\nfunc (U) Work() {}\n",
        ),
    ];
    assert_eq!(
        targets(project, "app/x_test.go", "fromTest"),
        ["app/x_test.go:Fake.Hello"]
    );
    assert_eq!(
        targets(project, "app/dot.go", "dotted"),
        ["dot/d.go:Thing.Work"]
    );
}
