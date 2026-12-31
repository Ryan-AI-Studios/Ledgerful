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
            if found.callee_symbol_id.is_none() {
                return format!(
                    "{} {}",
                    found.status.as_str(),
                    found.unresolved_callee.unwrap_or_default()
                );
            }
            found
                .each()
                .filter_map(|one| one.callee_symbol_id)
                .map(|id| names[id as usize].clone())
                .collect::<Vec<_>>()
                .join(" + ")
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

/// The parameter of an alias hides a type of the package.
#[test]
fn the_type_parameter_of_an_alias_is_no_type_of_the_package() {
    let project: &[File] = &[
        MODULE,
        (
            "app/a.go",
            r#"package main

type T struct{}

func (T) Run() {}

type Other struct{}

func (Other) Run() {}

type A[T any] = T
type B = T

func hidden(a A[Other]) { a.Run() }
func control(b B)       { b.Run() }
"#,
        ),
    ];
    assert_eq!(targets(project, "app/a.go", "hidden"), ["AMBIGUOUS Run"]);
    assert_eq!(targets(project, "app/a.go", "control"), ["app/a.go:T.Run"]);
}

/// Go refuses such packages, but the index reads them.
#[test]
fn aliases_of_two_packages_that_name_each_other_end_as_unknown() {
    let project: &[File] = &[
        MODULE,
        (
            "one/one.go",
            "package one\n\nimport \"ex.com/m/two\"\n\ntype A = two.B\n\ntype Kept struct{}\n\nfunc (Kept) Run() {}\n\nfunc use(a A, k Kept) {\n\ta.Walk()\n\tk.Run()\n}\n",
        ),
        (
            "two/two.go",
            "package two\n\nimport \"ex.com/m/one\"\n\ntype B = one.A\n",
        ),
    ];
    assert_eq!(
        targets(project, "one/one.go", "use"),
        ["UNRESOLVED Walk", "one/one.go:Kept.Run"]
    );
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

const GENERIC: File = (
    "app/gen.go",
    r#"package main

import (
	"maps"
	"os"
	"slices"
	"sync"
	"sync/atomic"

	"example.org/lib"
)

type Config struct{}

func (Config) Reload() {}
func (Config) Close()  {}
func (Config) Load()   {}

type Holder struct {
	p   atomic.Pointer[Config]
	all []*atomic.Pointer[Config]
}

type Wraps struct{ atomic.Pointer[Config] }

var shared atomic.Pointer[Config]

func opened() {
	f, _ := os.Open("a")
	f.Close()
}

func direct(p *atomic.Pointer[Config]) { p.Load() }

func loaded(p *atomic.Pointer[Config]) { p.Load().Reload() }

func held(h Holder) {
	h.p.Load().Reload()
	h.all[0].Load().Reload()
}

func global() { shared.Load().Reload() }

func embedded(w Wraps) { w.Load().Reload() }

func collected(m map[int]*Config) {
	for _, c := range slices.Collect(maps.Values(m)) {
		c.Reload()
	}
	all := slices.Collect(maps.Values(m))
	all[0].Reload()
}

func argued() {
	v := lib.Make[Config]()
	v.Reload()
	w := lib.Pair[Config, int](1)
	w.Reload()
}

func once() {
	get := sync.OnceValue(func() *Config { return nil })
	get().Reload()
}

func other() {
	v := lib.Make()
	v.Reload()
}
"#,
);

#[test]
fn a_generic_from_outside_can_hand_back_a_type_of_the_project() {
    let found = |caller: &str| targets(&[MODULE, GENERIC], "app/gen.go", caller);
    let reload = "app/gen.go:Config.Reload";
    let load = "UNRESOLVED Load";
    assert_eq!(found("opened"), ["UNRESOLVED Close"]);
    assert_eq!(found("direct"), [load]);
    assert_eq!(found("loaded"), [load, reload]);
    assert_eq!(found("held"), [load, reload, load, reload]);
    assert_eq!(found("global"), [load, reload]);
    assert_eq!(found("embedded"), [load, reload]);
    assert_eq!(found("collected"), [reload, reload]);
    assert_eq!(found("argued"), [reload, reload]);
    assert_eq!(found("once"), [reload]);
    assert_eq!(found("other"), ["UNRESOLVED Reload"]);
}

const SCOPES: File = (
    "app/scopes.go",
    r#"package main

type Loader interface{ Fetch() }

type Repo struct{}

func (*Repo) Fetch() {}
func (*Repo) Get()   {}
func (*Repo) Close() {}

type Cache struct{}

func (*Cache) Get() {}

func open() (*Repo, error) { return nil, nil }

func declared() {
	var l Loader
	l, err := open()
	_ = err
	l.Fetch()
}

func parameter(l Loader) {
	l, err := open()
	_ = err
	l.Fetch()
}

func named() (l Loader) {
	l, err := open()
	_ = err
	l.Fetch()
	return
}

func cased(v any) {
	switch x := v.(type) {
	case Loader:
		x, err := open()
		_ = err
		x.Fetch()
	}
}

func inner(l Loader) {
	{
		l, err := open()
		_ = err
		l.Fetch()
	}
	l.Fetch()
}

func headers(l Loader) {
	if l, err := open(); err == nil {
		l.Fetch()
	}
	for l, err := open(); err == nil; {
		l.Fetch()
	}
}

func swapped(x *Repo, y *Cache) {
	{
		x, y := y, x
		x.Get()
		y.Get()
	}
	x.Get()
}

type server struct{}

func (server *server) run() { server.stop() }
func (*server) stop()       {}

type client struct{}

func (client) stop() {}

func parameterAsType(server *server) { server.stop() }

func variableAsType() {
	var Repo Repo
	Repo.Get()
}

func caseAsType(v any) {
	switch server := v.(type) {
	case *server:
		server.stop()
	}
}
"#,
);

#[test]
fn a_short_declaration_only_assigns_a_name_of_its_own_block() {
    let found = |caller: &str| targets(&[MODULE, SCOPES], "app/scopes.go", caller);
    let loader = "app/scopes.go:Loader.Fetch";
    let repo = "app/scopes.go:Repo.Fetch";
    for caller in ["declared", "parameter", "named", "cased"] {
        assert_eq!(found(caller), [loader], "{caller}");
    }
    assert_eq!(found("inner"), [repo, loader]);
    assert_eq!(found("headers"), [repo, repo]);
    let get = "app/scopes.go:Repo.Get";
    assert_eq!(found("swapped"), ["app/scopes.go:Cache.Get", get, get]);
}

#[test]
fn a_variable_can_have_the_name_of_its_type() {
    let found = |caller: &str| targets(&[MODULE, SCOPES], "app/scopes.go", caller);
    let stop = "app/scopes.go:server.stop";
    for caller in ["run", "parameterAsType", "caseAsType"] {
        assert_eq!(found(caller), [stop], "{caller}");
    }
    assert_eq!(found("variableAsType"), ["app/scopes.go:Repo.Get"]);
}

#[test]
fn a_dot_import_from_outside_and_a_test_function_type() {
    let project: &[File] = &[
        MODULE,
        SCOPES,
        (
            "app/dot.go",
            r#"package main
import . "os"
func typed(x *File) { x.Close() }
func made()         { f, _ := Open("a"); f.Close() }
func own(r *Repo)   { r.Close() }
"#,
        ),
        (
            "app/x_test.go",
            "package main\ntype Getter func() *Repo\nfunc use(g Getter) { g().Get() }\n",
        ),
    ];
    let dot = |caller: &str| targets(project, "app/dot.go", caller);
    assert_eq!(dot("typed"), ["UNRESOLVED Close"]);
    assert_eq!(dot("made"), ["UNRESOLVED Close"]);
    assert_eq!(dot("own"), ["app/scopes.go:Repo.Close"]);
    assert_eq!(
        targets(project, "app/x_test.go", "use"),
        ["app/scopes.go:Repo.Get"]
    );
}

/// One file for each system, with other imports beside those of the types.
#[test]
fn twins_behind_build_tags_are_compared_by_their_packages() {
    let twin = |tag: &str, import: &str, alias: &str, differs: &str| {
        format!(
            "//go:build {tag}\npackage main\n\nimport (\n\t\"os\"\n\t\"{import}\"\n\t{alias} \"ex.com/m/store\"\n\tx \"ex.com/m/{differs}\"\n)\n\n\
             type Held struct {{\n\tF *os.File\n\tR *{alias}.Repo\n}}\n\n\
             func Open() (*os.File, error) {{ return nil, nil }}\n\
             func Many() []*os.File {{ return nil }}\n\
             func Own() *{alias}.Repo {{ return nil }}\n\
             type Kept = {alias}.Repo\n\
             func Differ() x.T {{ return x.T{{}} }}\n\
             var Log = Own()\n\
             var Made = {alias}.New()\n"
        )
    };
    let unix = twin("unix", "syscall", "store", "one");
    let other = twin("!unix", "strings", "st", "two");
    let project: &[File] = &[
        MODULE,
        ("app/a_unix.go", unix.as_str()),
        ("app/a_other.go", other.as_str()),
        (
            "store/s.go",
            "package store\ntype Repo struct{}\nfunc (*Repo) Fetch() {}\nfunc New() *Repo { return nil }\n",
        ),
        (
            "one/t.go",
            "package one\ntype T struct{}\nfunc (T) Step() {}\n",
        ),
        (
            "two/t.go",
            "package two\ntype T struct{}\nfunc (T) Step() {}\n",
        ),
        (
            "app/use.go",
            r#"package main

type Cache struct{}

func (*Cache) Close() error { return nil }
func (*Cache) Fetch()       {}

func outside(h Held) {
	f, _ := Open()
	f.Close()
	Many()[0].Close()
	h.F.Close()
	open := Open
	g, _ := open()
	g.Close()
}

func own(h Held) {
	Own().Fetch()
	h.R.Fetch()
	Log.Fetch()
	Made.Fetch()
	var k Kept
	k.Fetch()
}

func differs() {
	Differ().Step()
	d := Differ
	d().Step()
}
"#,
        ),
    ];
    let found = |caller: &str| targets(project, "app/use.go", caller);
    assert_eq!(found("outside"), ["UNRESOLVED Close"; 4]);
    assert_eq!(found("own"), ["store/s.go:Repo.Fetch"; 5]);
    assert_eq!(found("differs"), ["AMBIGUOUS Step"; 2]);
}

#[test]
fn constants_have_their_types() {
    let project: &[File] = &[
        MODULE,
        (
            "kind/kind.go",
            "package kind\ntype Kind int\nfunc (Kind) Say() {}\nconst Far Kind = 9\n",
        ),
        (
            "app/a.go",
            r#"package main

import "ex.com/m/kind"

type (
	Kind  int
	Other int
)

func (Kind) Say()  {}
func (Other) Say() {}

const Single Kind = 1

const (
	A Kind = iota
	B
	// C and D
	C, D Other = 1, 2
	E, F
	G = Kind(3)
	H
	N = 5
	O
)

func ofThePackage() {
	Single.Say()
	A.Say()
	B.Say()
	D.Say()
	F.Say()
	G.Say()
	H.Say()
	kind.Far.Say()
	N.Say()
	O.Say()
}

func local() {
	const (
		X, Y Other = iota, 1
		Z, V
	)
	const W = Kind(1)
	X.Say()
	V.Say()
	W.Say()
}
"#,
        ),
    ];
    let own = "app/a.go:Kind.Say";
    let other = "app/a.go:Other.Say";
    assert_eq!(
        targets(project, "app/a.go", "ofThePackage"),
        [
            own,
            own,
            own,
            other,
            other,
            own,
            own,
            "kind/kind.go:Kind.Say",
            // A plain number has no known type.
            "AMBIGUOUS Say",
            "AMBIGUOUS Say",
        ]
    );
    assert_eq!(targets(project, "app/a.go", "local"), [other, other, own]);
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

/// A disabled copy of the file with another type for the field (0880).
#[test]
fn a_type_in_a_disabled_file_does_not_count() {
    let project: &[File] = &[
        MODULE,
        (
            "app/a.go",
            "package main\ntype One struct{}\nfunc (One) Run() {}\ntype Two struct{}\n\
             func (Two) Run() {}\ntype Holder struct{ in One }\n\
             func use(h Holder) { h.in.Run() }\n",
        ),
        ("app/_a.go", "package main\ntype Holder struct{ in Two }\n"),
    ];
    assert_eq!(targets(project, "app/a.go", "use"), ["app/a.go:One.Run"]);
}

#[test]
fn a_method_of_a_type_written_for_each_build_is_linked_in_each() {
    let lock = "package plat\ntype Lock struct{}\nfunc (l *Lock) Hold() {}\n";
    let again = "package plat\ntype Lock struct{}\nfunc (l *Lock) Hold() {}\n\
                 func again(l *Lock) { l.Hold() }\n";
    let project: &[File] = &[
        MODULE,
        ("plat/lock_windows.go", again),
        ("plat/lock_unix.go", lock),
        (
            "plat/use.go",
            "package plat\ntype Other struct{}\nfunc (o Other) Hold() {}\n\
             func use(l *Lock) { l.Hold() }\n",
        ),
    ];
    assert_eq!(
        targets(project, "plat/use.go", "use"),
        ["plat/lock_unix.go:Lock.Hold + plat/lock_windows.go:Lock.Hold"]
    );
    assert_eq!(
        targets(project, "plat/lock_windows.go", "again"),
        ["plat/lock_windows.go:Lock.Hold"]
    );
}
