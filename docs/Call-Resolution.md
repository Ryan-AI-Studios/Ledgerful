# Call Resolution

How Ledgerful turns a call expression into a `structural_edges` row with an
optional `callee_symbol_id`.

## What this is

Resolution is a **unique-local-candidate heuristic**. When exactly one local
callable matches the rules below, the edge is recorded as `RESOLVED` with that
symbol id. That is a floor: “resolved to a unique local candidate,” not a
claim that the edge is the true runtime target with certainty.

Surfaces must **not** state or imply:

- that a `RESOLVED` edge is *the* call target with certainty, or
- that `UNRESOLVED` means “no local target exists.”

`UNRESOLVED` usually means the name is external (stdlib, crates.io, npm, PyPI)
or could not be narrowed to a single local candidate under the heuristic.
**Resolution counts are not a quality score** — most unresolved edges are
correctly external by design (see honesty ceiling below).

## Parts shipped

| Part | Status | What it does |
|------|--------|----------------|
| **A** | Shipped | Restrict candidates to `Function` / `Method`; same-file preference on collisions; one shared resolver for full + incremental index |
| **B** | Shipped | Read `qualified_name` (e.g. `Foo.new`); Python/TS method QN backfill; dotted member callees so `json.loads` / `axios.get` do not false-resolve to a local bare name or same-file Method |
| **C (module + import bindings)** | **Shipped (0092 Part 1)** | Persist per-file bindings (`file_bindings` / m54) from `use` / `mod` / imports; derive module paths; resolve `crate::` / `self::` / `super::` and first-segment-local callees **only** when an enumerable binding proves locality |
| **C (package roots / manifests)** | **Declined by default (0092 Part 2)**, except `Cargo.toml` for plain calls (0760) | Cargo workspace / nested `go.mod` / `tsconfig` paths / Python layout — gated; not built without a multi-package fixture |

## Algorithm (shared: `src/index/resolve.rs`)

Used by both `call_graph/` (full index) and `incremental.rs`.

**What is never a candidate (0753).** These limits come before the steps below.

- A symbol of another language, in every step, also for an exact qualified
  name. JavaScript and TypeScript count as one language, C and C++ as one. A
  call that then stays without a target is `AMBIGUOUS` when a callable of its
  name is in another language and one of the two files is C or C++, because it
  can be a foreign function call. Otherwise it is `UNRESOLVED`. A Rust method
  call is outside this: a C function was never a candidate for it.
- A method, for a plain Rust call `name()`. Only free functions remain.
- A function of another file, for a plain Rust call `name()`, unless a `use` or
  `mod` of the calling file names it or the file has a glob import. Without one,
  the name is mostly a closure or a parameter. A function that `include!` or a
  macro brings into the file is missed; `dead-code` counts it as unknown.
  A glob that leads only to another crate, such as `use std::fmt::*`, brings in
  no function of the project (0799). Any other glob still counts.
- For a plain call or `new name()` of Python, TypeScript or JavaScript: a method,
  and a function of another file when the calling file is not given the name; see
  [A name the file is given](#a-name-the-file-is-given-0799).
- A symbol of a Cargo test, bench or example folder, for a Rust method call on
  an unknown receiver and for a plain Rust call that no `use` or `mod` of the
  file names, unless the caller is in such a folder too. The folder is
  `tests`, `benches` or `examples` beside a `src` folder or at the root of the
  repository, never a folder inside `src`. A crate without a `src` folder, below
  the root, is not recognised. A call with a path, such as `TempEnv::set()`,
  follows the steps below unchanged. A glob import does not name the function.

**What a Rust call cannot reach (0762).** These two filters work on the
candidates of every Rust call, also behind imports and paths, before they are
counted. Implemented in `src/index/resolve/reach.rs`.

- *Visibility.* Without `pub` (or with `pub(self)`), a function is reached only
  from its module and the modules below it; with `pub(super)`, from the parent
  module and below; with `pub(in path)`, from that module and below; with
  `pub(crate)`, from the same crate. An integration test, bench, example or
  binary is another crate than the library. Methods of `impl Trait for Type` and
  of a `trait` have no visibility of their own.
- *Number of arguments.* `x.name(a)` needs `self` and one other parameter;
  `Type::name(x, a)` counts `self`. A C-variadic function is exempt.

In doubt the candidate stays. The module tree comes from the `mod` lines,
`#[path]` included, up to a crate root of Cargo's layout. A file that no such
line leads to (a module declared inside a macro or an inline module, an
`include!`d file, a crate root that `Cargo.toml` puts elsewhere) is exempt from
the visibility filter, as caller and as target. So is every file with the name
of a module that is declared inside an inline module or under a conditional
`#[path]`, and what is below it. The number of arguments is not
checked for a function with a `cfg` on a parameter or with an attribute that is
not known to leave the parameters alone. Neither filter applies when two
declarations that share one index row, such as `cfg` twins, differ.

`ledgerful index --incremental` reads all Rust, `.js`, `.jsx` and `.tsx` files once more on an index
that an older release wrote. `watch` alone does not, and keeps the candidates of the
files that it has not read again.

`watch` also keeps the calls into a file that it reads again from the files that
it does not. Such a call keeps its status and evidence when the file still has a
symbol of the same qualified name, name and kind and, for Rust, the same
visibility and number of parameters. Other languages, and Rust rows that a
release without these facts wrote, are matched by name and kind alone; so is a
Rust function with neither fact, such as a `pub` one with an unknown attribute.
Where the file has another function of the name, it must also stand in the same
inline modules as before (0806).
Otherwise the call is `UNRESOLVED` under the bare name until the next `index`;
`watch` does not resolve it again. The edge of a function handed over by name is
deleted instead (0797). The call graph reads as `incomplete` after
every batch until that index.

When one candidate is left, it is `RESOLVED`. That claims only that the others
were not possible, not that this one is the target: the name can still be a
closure, a macro or a symbol outside the index.

1. **Normalize** the callee for QN lookup: replace `::` with `.` (`Foo::new` → `Foo.new`).
   A plain call whose name an import of the calling file binds is decided by
   the import first; see [A plain call and its import](#a-plain-call-and-its-import-0760).
2. **Module + binding arm (0092, ahead of QN)** for multi-segment names:
   - `crate` / `self` / `super` rooted paths expand via the caller's module path
     and match callables whose declaring file sits under the target module.
   - First-segment-local callees resolve **only** when the caller file has an
     **enumerable** binding for that segment that proves locality (`use` of a
     `crate`/`self`/`super` path, or a `mod` declaration).
     Example: `pub mod fs;` + `fs::write` may resolve to local `crate::…::fs`;
     `use std::fs;` + `fs::write` stays **`UNRESOLVED`**. Wildcards
     (`use foo::*`) are stored as non-enumerable and never prove locality.
   - Name-only matching of a path segment against a global module-name set
     (without a binding) is forbidden.
   - **Rust `use path::Name` of a local path (0731)**, also with `as Alias`. A
     leading `self` or `super` is read from the module of the calling file.
     `Alias::method` is then looked up in this order, always with the imported
     `Name`, and the first step that finds a candidate decides:
     1. `method` in the module `path::Name`;
     2. `Name.method` in the module `path`;
     3. `Name.method` anywhere in the index: one callable is `RESOLVED`;
        several callables, or two declared types with that name, are
        `AMBIGUOUS`. `pub use` is not followed; this step finds a re-exported
        type only because its name is unique, so it can still pick a type that
        the import does not mean, for example when the import re-exports a
        type of another package.

     The index does not store whether a `use` stands in an inline module such as
     `mod tests`. So the first two steps read `super` both ways, from the file's
     module and from a module inside it. If both find a method and these differ,
     or one finds it and the other names a declared type without it, the call is
     `AMBIGUOUS`, except when the file itself adds the method in an `impl` of a
     type it does not declare. If neither finds one, step 3 decides. A type that
     the file has only from `use other::*` or a `type` alias is not seen here, so
     a type of that name in the parent module can be taken instead.

     A name that two `use` declarations of one file bind to different paths is
     not looked up this way: one of the paths is taken as a module, as before
     0731. In a path of several segments, an import of the package by its own
     name (`my_crate::Type`) counts as external and stays `UNRESOLVED`.
3. **Qualified match** (when the name contains `.` or is an exact QN key): among callable kinds only.
   - 1 match → `RESOLVED`
   - \>1 → `AMBIGUOUS`
   - 0 and multi-segment → **`UNRESOLVED` always** (no bare-segment fallthrough). This keeps
     `json.loads` / `axios.get` external even when a same-file Method is named `loads` / `get`.
     The exceptions are a name whose first part is a variable that holds an object of a known
     class, see [a method called on a variable](#a-method-called-on-a-variable-0845), and a
     name whose class a field or a written type gives, see
     [a method called on a field or a typed name](#a-method-called-on-a-field-or-a-typed-name-0847).
     A Python [call on a class](#a-method-called-on-a-class-in-python-0850) is one too, and
     can also replace the `AMBIGUOUS` of two or more matches.
   Type arguments are ignored (0740): `x.get::<T>()` is read as the method call
   `x.get()`, and `size_of::<T>()`, `a::b::<T>()` or `Type::<T>::new()` as
   `DIRECT` calls of `size_of`, `a.b` and `Type.new`.
4. **Rust method calls** (`x.name()`, 0739) and **`Self::name()`** (0740) skip
   steps 1 to 3. The type of a receiver is unknown, except for `self`.
   - `Self::name()` in a method of the type or trait `T` is `RESOLVED` to
     `T.name` of the calling file, if there is exactly one. Otherwise it stays
     `UNRESOLVED` as `Self.name` (an enum variant such as `Self::Ready(..)`, or a
     derived `default`). Inside a nested `fn`, and for `Self::Assoc::name()` or
     `<Self as Trait>::name()`, the steps above apply as before. Dead code counts
     a method as unknown, not dead, when an unlinked call of one of these forms
     has its name.
   - `self.name()` in a method of the type or trait `T` (not `self.field.name()`,
     not inside a nested `fn`) is `RESOLVED` to `T.name` of the calling file, if
     there is exactly one.
   - Otherwise only methods (`Type.name`) of Rust files are candidates. A free
     function, a symbol of another language or, from product code, a method of
     a test program is never one.
   - A name that is a method of the Rust standard library (a fixed list in
     `src/index/std_methods.rs`), or `build`, `close`, `finalize` or `query`,
     which many other crates use, is not bound: `AMBIGUOUS` with a candidate,
     else `UNRESOLVED`.
   - Any other name follows step 5.
5. **Bare single-segment match**, callable kinds only:
   - 0 → `UNRESOLVED`
   - 1 → `RESOLVED`
   - \>1 and exactly one candidate in the caller file → that one (`RESOLVED`)
   - else → `AMBIGUOUS`

Callable kinds (locked): **`Function`**, **`Method`**.

Full-index (`call_graph/builder.rs`) and incremental (`incremental.rs`) both convert DB rows via
`resolve_candidate_from_row` + `build_resolve_maps`, then call `resolve_callee` with the
caller's module path and bindings.

### The caller of a call (0784)

A call belongs to the indexed function around it, by position. Extractors give the
name of the enclosing function and the byte where the call starts. `lookup_caller_id`
takes, in this order: the innermost function of that name around the byte; the innermost
function around it, for a nested function without a row of its own; the row with the
qualified name and kind that the function has in the file, for functions that share one
row; the last function of the name. When the file has no function of a bare name (a
handler, a function literal, a lambda), it is the innermost function around the byte,
else the last symbol of the name. Any other call outside every
indexed function gets no edge, such as one in a test callback or in `memo(() => ..)` at
the top of a file. Java constructors and methods are matched by qualified name.

The index keeps one row per name and kind of a file. A Rust item in the tests of a file
that has the name of an item outside them has the qualified name `tests::render`, with
the inline modules around it (0783). A plain call, or one with `self::`, goes to such a
function only from inside its module; every other call goes to the one outside the tests,
and a path from another file leads to the one in the tests only when it names that
module (0806). Methods, and a
`#[cfg(test)]` twin in the same module, still share one row: that of the item outside
the tests.

The same holds for functions inside functions, in Rust, TypeScript, JavaScript and
Python (0796). Where functions of one name in a file have different functions around
them, each one that is inside a function has them in its qualified name: `one::help`,
`Queue::run::help` in a method, `tests::my_test::help`. The separator is `::` in every
language, as a dot would read as a method of a type. A helper without a namesake keeps
its bare name, and twins inside the same function, such as for two `cfg`, share one row.
A plain call goes to the namesake of the nearest function around it that has one, else
to the one outside any function. With neither, a call in that file is not linked, unless
the file imports the name. Such a helper is never the target of a method call, of a call
from another file or of a name after `self::`. Anonymous functions, such as the closures
of `describe` and `it`, give no name to what is inside them.

**Where a function inside a function is seen (0801).** It is seen from the function that
holds it and from everything inside that one: a sibling helper, a closure, a callback, the
wrapper of a decorator, a method of a class there. An anonymous function holds it as well,
so a named function in a `describe` callback sees the helpers of that callback. (A call
straight from an anonymous test callback has no calling symbol and gives no row, see "Uses
outside any function".) Outside, a call or a name is not linked to it, also when the file has no other function of the name.
An import of the name then counts. A function stays in sight of the whole file when its
holder says `global name` (Python), assigns `window.name` or `globalThis.name`, or gives
the name in `Object.assign(window, { name })`. It is
also seen where its holder hands it out under its own name:
`var Row = (function () { function Row() {} return Row; })()`, and `decode = _make()`
with a `decode` inside `_make`, or `const { send } = createStore()` where `createStore`
is a function of any form. `await make()`, `make() as Api`, `old || make()` and either
result of `a ? make() : b` count like `make()`, and `{ send = none }` like `{ send }`.
Handed out in another way, it is not.
A Rust `fn` in an inner block counts for its whole function.

**A helper of another inline module (0800).** A Rust test module can take a helper from
a second inline module of its file, such as `use super::test_util::*;`. A plain call, or a
function handed over by name, then goes to that function: also after `use` of the name,
under an alias, or with `crate::..::test_util::help` or `self::sub::help`. `super::*` keeps
leading to the module above and to what that one takes. A name that is taken goes before a
glob, and a function without `pub` is seen only in its own module and the modules inside
it. When two globs in sight have the name, the call is `AMBIGUOUS`. Only the `use` of
the module that the call is in counts, and one in a function body only inside that function.
A call whose module neither declares the name nor has a `use` that can give it is
`UNRESOLVED`, unless a macro in sight can bring it in: `include!`, or one around a `use`
or a `mod`, such as `cfg_if!`. All of this applies only in a file where a `use` names one of its inline
modules, where two inline modules have a function of one name (0806), or where two globs
stand in one place. In a file with a glob inside an inline module or a function, the globs
and the names that several `use` take from different paths count by their place too. Other
files are read as before.

**One name in several inline modules (0806).** Rust functions of one name in different
inline modules of a file each have a row. The one outside any module keeps its bare name;
without one, that of the first module does. The others get their modules in front:
`imp::open`, `option::deep::serialize`. Modules with a `#[cfg(..)]`, such as two `mod sys`
for two systems, hold one function for several builds: they share a row, that of the last.
Methods and types of one name still share a row.

A path is read from the module that the call is in: `super::open()`,
`super::small::add()`, `crate::imp::small::add()`, `imp::large::add()` after
`use crate::imp;`, and also `super::Type::new()` from a test module. It leads to the
function that stands in exactly that module, whether the module is a file or an inline
one. When there is none, the other rules here decide.

When a file has several functions of a name and each stands in an inline module, the bare
name alone never decides. A call that reaches the file, from outside or from its own top
level, goes to the function that the file passes on: `pub use safe::open;`,
`pub use safe::*;`. Only a `use` at the top level of the file counts, not one of its tests or
of a function. A glob in sight of the call that names the module, `use crate::net::aio::*;`,
decides first, the nearest before the others. Without such a `use`, or when two lead to different functions, the call is
`AMBIGUOUS`.

### Which script values are functions (0802)

In TypeScript and JavaScript these are functions of the index: `function name() {}`,
`function* name() {}`, methods, and an arrow function, function expression or generator
function expression that is the value of a variable, of a class field or of `export
default`. The name is that of the variable or field, never the own name of the expression,
which is seen only inside it. A call of that own name inside it is one of a value and is
not linked, except in the function of a module (0814, below) and where 0815 (below) says
so. A callback, a destructuring and a value in an object give no function, except the
object that 0815 reads.

`exports.name = ..` and `module.exports.name = ..` with such a value, outside any
function, give the public function `name` of the file. When the file declares a
function `name` outside any function, that one keeps its row and the assignment gives
none. Another file reaches it as any function, with `require` or `import`. In its own
file a plain `name()` is not this function, as JavaScript has no such name there, so an
import or `require` of `name` counts, as in `exports.load = () => load()` around an
imported `load`. `var name = exports.name = ..` does give the name.

Not read: `this.bar = ..`, `obj.bar = ..` of a plain object, `exports['name'] = ..`,
`module.exports = class {}` and object literals other than that of 0815.
`exports.name()` is not linked.
`a.name()` of `const a = require(..)` is, see
[A call through a module](#a-call-through-a-module-0803).

### A method written on a prototype (0815)

In TypeScript and JavaScript these statements, outside any function, give the method
`X.name`:

- `X.prototype.name = <function>`;
- `p.name = <function>` after `const p = X.prototype` (also `let` or `var`), when `p` is
  declared once outside any function and the file assigns nothing to a variable `p`;
- `X.prototype = { .. }`, for each key that is a plain name and has a method or a function
  value;
- `X.name = <function>`, a static method.

`<function>` is an arrow function, a function expression or a generator function
expression. The file must declare `X` outside any function as a function, a class, or a
variable whose value is one. Every declaration of `X` outside functions has to be of that
kind, and no assignment outside functions may give `X` another value. `module`, `exports`
and `window` are never such an `X`. The method is public when `X` is declared with
`export`, as a class is; `module.exports = X` does not make it public.

Where a class or an interface named `X` in the file has a method `name`, or a field `name`
with a function, that one keeps its row and the assignment gives none. Calls and uses in
the body belong to the method. `this.name()` in it follows
[`this.name()` and `super.name()`](#thisname-and-supername-0816). Not read:
`Object.assign(X.prototype, ..)`, `X.prototype.a = X.prototype.b`,
`Object.defineProperty` and names in brackets.

Calls from elsewhere follow the [rules for methods of a class](#a-method-of-a-class-0818).

The own name of a function expression means that function inside it when the expression
is, outside any function, the value of a variable, of `exports.name` (unless the file
declares a function `name`) or of a method named above:
`X.prototype.each = function each() { each(); }` links its recursion. The own name of a
class field or of `export default` is not linked.

`ledgerful index --incremental` reads the script files of an older index once more. Run
`ledgerful index --analyze-graph` to rebuild the call graph.

### A method of a class (0818)

In TypeScript and JavaScript these calls name the class or function `X` of the method:

- `X.name()` where an import gives `X`: `import { X } from ..`, `import { X as Y } from ..`,
  `import X from ..`, `const X = require(..)`, `const { X } = require(..)` and
  `const X = require(..).X`. The import is
  followed as for [a call through a module](#a-call-through-a-module-0803), also through
  files that pass `X` on, and the call goes to the method `name` that the file of `X` writes
  for it. A parameter or another variable `X` around the call is not the import.
- `new X(..).name()` with an imported `X`, also of a `require` inside the function, or one
  that the file declares. A parameter or another variable `X` around the call is neither.
- `X.name()` in a file with an `X.name` goes to that one, also when another file has the
  same pair. There a parameter or local variable `X` is not told apart from `X`.

A method that only a base class of `X` has is found for `new X(..).name()`
[from a class above it](#a-method-from-a-class-above-an-imported-one-0898), not for `X.name()`; inside a class see
[`this.name()`](#thisname-and-supername-0816). An `import` that leads to a file without the
method, or to a package, leaves `X.name()` unlinked; after a `require` the next rule holds.

Without such a name the only method of the project with the name is meant: `expression.name()`
goes to the only method `name`, `X.name()` to the only `X.name`. Not for a call on a call, a
construction or a literal, which goes by its class only, in
[Python](#a-row-of-calls-in-python-0908) and in
[TypeScript and JavaScript](#written-types-in-typescript-0907).
A Python [call on a class](#a-method-called-on-a-class-in-python-0850) that is sure goes to that
class.
Not when `name` is one that arrays,
strings, maps, promises or other built-ins have too, such as `push`, `get`, `join` or `then`
(the list is in `src/index/std_methods.rs`): `parts.map(..).join()` is no call of a method
`join` of the project. This leaves out true calls of such a method on a value, as in
`makeList().push(x)`. `X.push()` still counts when a module gives `X` in a form that is not
followed: `const X = require('./x') || {}`, or a file that passes it on in such a form,
`module.exports = { ...models }` or `module.exports = require('./x')`.
`require('./file').name()` still goes to a method of that file.

`dead-code` does not score a method of a script as unreachable when some call `x.name()` of
its name has no known target, or stands outside the functions that have a name. Python has
[its own rules](#unused-code-in-python-0909) beside the same one.

### A method called on a variable (0845)

`kit = Kit()` then `kit.run()` in Python, and `const kit = new Kit()` then `kit.run()` in
TypeScript and JavaScript, are a call of `Kit.run`. So is `Kit().run()` in Python (`new
Kit().run()` of a script is [a method of a class](#a-method-of-a-class-0818)).

**The variable.** `kit` is the nearest variable of that name around the call. In a script
that construction is the only binding of its scope. A Python variable
[can have several](#a-python-variable-with-several-bindings-0905). A call in a function inside
sees the same variable.

- Script: `const`, `let` or `var kit = new Kit(..)`, also in brackets, with `as T`,
  `satisfies T` or `!`. The file never assigns `kit` again. `Kit` is a plain name.
- Python: `kit = Kit(..)` or `kit: Kit = Kit(..)` in a function or the module. Every other
  binding of `kit` there, in a branch too, says the same by the
  [rules of several bindings](#a-python-variable-with-several-bindings-0905), and the file has
  no `global kit`, `nonlocal kit` or `del kit`. A class body is not read, and
  `with Kit() as kit` is not followed, since `__enter__` can return anything.

**The class** is what `Kit` means where the object is made, also under another import name:
a class that the file declares outside functions and classes (Python) or once (script), or
one that an import gives, followed as for [a method of a class](#a-method-of-a-class-0818).
It does not need a constructor or `__init__`, and it can be a dataclass.

A class of the calling file without the method asks the class that it extends, by the rules of
[`this.name()`](#thisname-and-supername-0816) and
[`self.name()`](#selfname-clsname-and-supername-in-python-0823). An imported class without the
method can have it [from a class above it](#a-method-from-a-class-above-an-imported-one-0898),
and so can the class of `new Kit().name()` in a script.

**Never a guess.** In every other case the call stays as it was, `UNRESOLVED` unless another
rule links it. These rules never send it to the only method `run` of the project. Not linked
by them:

- the file assigns `kit.run` or `Kit.run`;
- a script's `Kit.prototype.run = ..`, also through `const p = Kit.prototype`, when the class
  body writes `run` itself. A `run` that only the prototype has is linked (0815);
- a script's `get` or `set` of the name, or a name in the class that is no method;
- a script function that is `static` only, also `Kit.run = function ..` in the file of an
  imported `Kit`. For a `static run` in a class of the calling file the class that it extends
  is asked, as `this.name()` does. A class with a `static run` and a method `run` is linked,
  as the two share one entry in the index;
- in Python a property, a nested class or a name that the body or a method gives a value
  (`self.run = ..`); a class with a written `metaclass=` other than `abc.ABCMeta` (or
  `ABCMeta` of `from abc import ABCMeta`), or with a decorator other than `dataclass`,
  `dataclasses.dataclass`, `total_ordering`, `functools.total_ordering`, `final`,
  `typing.final`, `runtime_checkable`, `typing.runtime_checkable` or
  `typing_extensions.runtime_checkable`, itself or on the base in the file that has the
  method; a class that closes `self.name()` as a whole, as with `__getattribute__`
  ([below](#selfname-clsname-and-supername-in-python-0823));
- a `Kit` that is a parameter or a local, or a Python class whose name the module binds again;
- `new ns.Kit()` as the value of a variable, `await new Kit()`, and in JavaScript factories. A
  function of Python or TypeScript gives its class by its return type
  ([Python](#a-method-called-on-what-a-function-returns-in-python-0903),
  [TypeScript](#written-types-in-typescript-0907)), and `kit = lib.Kit()` is the class
  [behind its module](#a-class-behind-its-module-in-python-0904);
- a method that is handed over, `list.map(kit.run)` or `Thread(target=kit.run)`: it is not a
  use, as `new Kit().run` is none.

Not seen: `setattr`, `Object.assign`, `Object.defineProperty`, `Kit.prototype['run'] = ..`
(for a method that the class itself has; for one from above see
[A method from a class above an imported one](#a-method-from-a-class-above-an-imported-one-0898)),
a Python `type Kit = ..` alias, a `__new__` that returns another object, a prototype method
of an imported class that another file replaces, or that the calling file replaces through
an alias, and a Python class whose own file binds its name again by `:=` or `except .. as`,
for a file that imports it. A class with `__new__` keeps its link, as most of them, such as
singletons, return their own.

`Kit().run()` in Python keeps the answer that it had before when its class or method is not
sure; that rule goes by the name `run` alone.

A file is read for this only when the project has a method of the called name. `index` and
`index --incremental` build the call graph anew; `watch` does not read the callers again.
`ledgerful index --incremental` reads the script and Python files of an older index once more.
Run `ledgerful index --analyze-graph` to rebuild the call graph.

### A method called on a field or a typed name (0847)

`self.db.fetch()` in Python, `this.repo.save()` in TypeScript and JavaScript, and
`client.get()` on a parameter `client: Client` in Python and TypeScript are a call of that
method of the class. The class and the method are then found as for
[a method called on a variable](#a-method-called-on-a-variable-0845).

**A field of a Python class.** `self` has to be the first parameter of a method around the
call that is no `staticmethod` or `classmethod`, and nothing binds it again on the way. All
places of the class body and its methods that bind the field have to say the same one class:

- `self.db = Database(..)`, or `db = Database(..)` in the class body;
- `self.db: Database = ..`, or `db: Database` in the class body, also in a dataclass. A value
  that is a call of a plain name which does not start with a lowercase letter says the class
  instead of the type, as for a variable;
- `self.db = db` where `db` is a typed parameter that is bound nowhere else;
- `self.db = None` says nothing.

Any other binding makes the field unsure: another value, a loop, `with .. as`, a tuple, an
augmented assignment, `del`, `cls.db = ..`, `Kit.db = ..` for the class `Kit` itself, or a
`def`, `class` or `import` of the name in the class body.

**A field of a script class.** `this` has to be an object of the class: in a method, a
constructor, a field value or an arrow function in them, not in a `static` member, a
`function`, a method of an object literal or a nested class. The field can be `this.#repo`.

- A written type decides alone: `repo: Repo` or `repo?: Repo` in the class body, and a
  constructor parameter `private repo: Repo` (also `public`, `protected` and `readonly`).
- Without one, every place says the same class: `repo = new Repo()`, `this.repo = new Repo()`,
  or `this.repo = repo` with a typed parameter. `null` and `undefined` say nothing.
- A method or accessor of the name, another value, `delete`, `++`, an augmented or
  destructuring assignment make the field unsure. `this['repo'] = ..` counts as `this.repo = ..`.

**Base classes.** When the class binds no such field, the classes above it in the same file
are asked, as far as they are known for [`this.name()`](#thisname-and-supername-0816) and
[`self.name()`](#selfname-clsname-and-supername-in-python-0823). An imported base class gives
nothing. A subclass that binds the field to another class does not matter.

**A typed parameter** also counts in nested functions that do not bind the name. In Python the
function binds the name nowhere else. In TypeScript a later assignment is allowed, as the
compiler checks it. The default value of a later parameter sees the parameter in TypeScript, and
not in Python. Calls through `?.` and `!` count.

**A typed variable.** `const kit: Kit = make()` and `kit: Kit = make()` use the written type.
A construction (`new Kit()`, `Kit()`) says the class itself. In Python a call of a name that
starts with a lowercase letter is tried as a construction first, and the type is used when it
gives no method.

**Forms of a type.** A plain class name, and in Python
[one behind its module](#a-class-behind-its-module-in-python-0904), `lib.Kit`. In Python also as a string, `Kit | None`,
`None | Kit` and `Optional[Kit]`
(also `typing.Optional[Kit]`), with the name in quotes or not. In TypeScript also `Kit | null`
and `Kit | undefined`. A class with arguments is that class: `Repo[User]` in Python and
`Repo<User>` in TypeScript (0898). `list[Kit]` and `Partial<Kit>` are therefore a `list` and a
`Partial`, not a `Kit`. Every other form gives nothing, such as `Kit | Other`,
`typeof Kit` or, in TypeScript and JavaScript, a qualified name. A type parameter of the name hides the class, and so does a
TypeScript `type` or `interface` of the name that is declared inside a block.

**Where the name is looked up.** Where the type is written, or the object made. An import
under `if TYPE_CHECKING:` counts.

**Type-only imports.** `import type { Kit }`, `import { type Kit }` and `import type Kit` of
TypeScript count for a written type, outside any block and when nothing else binds the name
around the type. They never count for a value: `new Kit()`, a call or a value use keeps what
it had. A written type also follows a name that a file takes in this way and passes on
(`export { Kit }`), `export type { Kit } from './kit'`, `export { type Kit } from './kit'` and
`export type { Kit }` of a class that the file declares or imports. `import type * as ns` and
`export type * from` are not followed.

**Interfaces.** An interface, a `Protocol` or an abstract class is linked to its own method,
which is what the code names. Nothing is guessed about the classes that implement it. A script
interface is followed when the calling file declares it outside any block, or a file that
declares it gives it out: `export interface`, `export default interface`, `export { I }` or
`export type { I }`, also through the type-only forms above.

**What changes.** A call that is stored with its object, such as `self.db.fetch`, changes only
when it was `UNRESOLVED`, but for a Python `kit: Base = lib.Kit()`, which is a `Kit` since
[0904](#a-class-behind-its-module-in-python-0904). `this.#repo.save()`, `this.repo?.save()`, `this.repo!.save()` and
`client!.get()` are stored by the method name alone (`save`, `get`). They go to the sure class
first, as Python's `Kit().run()` does, also when the name alone linked them to another method
or left them `AMBIGUOUS`. Without a sure class and method a call keeps what it had: for these
forms that is the answer by the name, which can be a link to the only method of the name, and
a call with its object is never linked in that way.

Not linked: `self.a.b.c()`, a field that is given what a function returns (`self.db = make()`;
a variable is linked in [Python](#a-method-called-on-what-a-function-returns-in-python-0903)
and [TypeScript](#written-types-in-typescript-0907)), in JavaScript the result of a function,
a field of another
object (`app.db.fetch()`; TypeScript follows
[written field types](#a-method-called-on-what-a-field-holds-in-typescript-0912)), a method that is handed over, `getattr`, a field that is bound only
from outside the class, and a method that the file assigns on a field (`self.db.fetch = ..`). Not seen:
`setattr`, `Object.assign`, and a field that is set through another name of `this` or `self`.

A file is read for this only when the project has a method of the called name.
`ledgerful index --incremental` reads the script and Python files of an older index once more.
Run `ledgerful index --analyze-graph` to rebuild the call graph.

### A method called on a class in Python (0850)

`Kit.create()` is a call of the method `create` of the class `Kit`, when `Kit` is surely one
class of the project at that place. The method can be a `@classmethod`, a `@staticmethod` or
an ordinary method, as in `Kit.setup(self)`.

**The class** is what `Kit` means [where an object of it is made](#a-method-called-on-a-variable-0845):
a class that the file declares outside functions and classes, or one that an import gives,
also under another name, by an import inside a function, a relative import or a re-export
through `__init__.py`. An import under `if TYPE_CHECKING:` counts, as it does for `Kit()`.
A module that is imported whole can name it too: `kit.Kit.create()`
after `from pkg import kit`, `k.Kit.create()` after `import pkg.kit as k`, and
`pkg.kit.Kit.create()` after `import pkg.kit`.

A class of the calling file without the method asks the class that it extends, as for a
[variable](#a-method-called-on-a-variable-0845). An imported class without the method can have
it [from a class above it](#a-method-from-a-class-above-an-imported-one-0898). A name that holds an object in the sense of that section is that object, not a class.

**What changes.** A call that was `UNRESOLVED` or `AMBIGUOUS` gets the method of the class. A
call that was already linked keeps its target. A miss stays as it was: the call is never sent
to the only method of the name.

**Never a guess.** These rules do not link:

- a `Kit` that is a parameter, a local, a loop variable or a type parameter, one that the file
  also binds to something else, before the call or after it, or has under `global`,
  `nonlocal` or `del`;
- code that runs before the class of the calling file is bound: above the class, in its body,
  and in a default value or decorator inside it. A call in a method of the class is linked;
- a call when the calling file assigns `create` on anything but `self` and `cls`, as in
  `Kit.create = other` or `kit.Kit.create = other`, and `kit.Kit.create()` also when it
  assigns `Kit` so (`kit.Kit = other`);
- a name that two imports give, in the branches of `try` or `if`, when one of the two classes
  does not have the method, itself or from a class above it. This holds for a call on an
  object of it too;
- a name that the class body gives a value (`create = other.create`), a property, a nested
  class, and a name that the file of the class assigns as `Kit.create`. So is a name that a
  method assigns to its own object (`self.create = ..`), although `Kit.create` is then still
  the method;
- a class that is [not sure for its objects](#a-method-called-on-a-variable-0845): with a
  `metaclass=` or a decorator that is not accepted there, or with `__getattribute__`;
- a class of a package from outside the project, a name that only `from a import *` gives,
  a deeper value (`Kit.db.run()`), `Outer.Inner.create()`, and a name such as `Kit.__create`,
  which Python changes.

Not seen: `setattr`, an assignment to the method from a third file, and a name that a
metaclass of an imported base adds or replaces. A `__getattr__` on a metaclass changes only
names that the class does not have, and those are not linked.

`index` and `index --incremental` build the call graph anew; `watch` does not read the callers
again. Run `ledgerful index --analyze-graph` to rebuild the call graph.

### A method called on what a function returns, in Python (0903)

`coll = client.create_collection("a")` then `coll.add(..)` is a call of `Collection.add` when
`create_collection` is written `-> Collection`.

**The call.** The variable is bound as [for a construction](#a-method-called-on-a-variable-0845),
to `f(..)` or `await f(..)`, and `f` is surely one function or method of the project:

- a function of the file or an imported one: `make()`, `lib.make()`;
- a method on an object whose class is known: `client.create()` after `client = Client()` or
  with a parameter `client: Client`, `Client().create()`, `self.db.open()`, and `self.create()`
  or `cls.create()` in a method;
- a method on a class: `Kit.load()`.

The object can itself come from such a call, up to five steps in a row.

**The type** is the written return type of `f`, in the forms of
[a written type](#a-method-called-on-a-field-or-a-typed-name-0847): a plain name or
`models.Kit` ([behind its module](#a-class-behind-its-module-in-python-0904)), in quotes or
not, `| None`, `Optional[..]` and `Kit[T]`. It means what it means in the file of `f`: a class
that this file declares or imports, also under `if TYPE_CHECKING:`. `Self` (also `typing.Self`)
is the class of the object or class that the method was called on, so `Below.load()` of an
inherited `load` gives `Below`.

An `async def` gives its type only with `await`, and a plain `def` only without.

**The order.** A construction `Kit()` or `lib.Kit()` says the class first, then the written
type of the variable, then the return type.

**In doubt nothing is linked:**

- the file of `f` declares it twice, also with `@overload`, or gives the name another value
  (`make = wrap(make)`), or `f` is nested in a function or in a nested class;
- `f` is a generator, or has a decorator `property`, `cached_property`, `contextmanager` or
  `asynccontextmanager`, also with a module in front. **Limit:** every other decorator is taken
  to keep what is written;
- the return type is a type parameter or a `TypeVar`, a name that the class body of the method
  declares, a name with two or more dots such as `a.b.Kit`, or any other form;
- `f` is a parameter or a local at the call, or the variable is bound in a way that the rules
  of [a variable](#a-method-called-on-a-variable-0845) take as unsure;
- the calling file assigns the method on the variable (`coll.add = ..`) or on the name of
  the class.

Not linked: `with f() as x`, a loop over what a function returns, a field (`self.db = make()`),
a function without a return type, and JavaScript. TypeScript has
[rules of its own](#written-types-in-typescript-0907). `f().run()` in one expression
follows the same rules, as [a row of calls](#a-row-of-calls-in-python-0908).

`ledgerful index --incremental` reads the script and Python files of an older index once more.
Run `ledgerful index --analyze-graph` to rebuild the call graph.

### A row of calls in Python (0908)

`Search().rank(1).where(2)`, `self.querybuilder().from_(t)` and `(await make()).run()` call a
method on what another call gives. Each call of the row is asked for its class, by the rules of
[0903](#a-method-called-on-what-a-function-returns-in-python-0903) and
[0904](#a-class-behind-its-module-in-python-0904):

- a construction, `Search()` or `lib.Search()`;
- a function or method with a written return type, where `Self` is the class of the object that
  the method was called on;
- the same for a method on a class, and on an object that is known, as `self.db.cursor()` or
  `s.rank(1)` with a variable `s`.

The last method is that of the class that the row leads to, also from a class above it (0898,
0906). Up to five method calls in a row are followed. Brackets, `await`
and `(s := make())` can stand around a part, and a variable that holds a row,
`s = Search().rank(1)`, is as one that holds a call. A
call with more than five others in front of it has no target.

**Only by its class.** A method called on a call, on a construction or on a literal (a string,
f-string, number, list, dict, set, tuple or comprehension, also in brackets) has no target when
no class is sure, and neither has `(yield x).run()`. The only method of that name in the project
is no longer meant for it. Before, `Query().where(1)` of a package from outside went to a
`where` of the project. So have no target: `make().run()` without a return type,
`type(self)().run()`, `self.__class__().run()`, `cls().run()`, `Kit[int]().run()`,
`getattr(a, "b")().run()`, a construction of a class that is not surely one, such as a decorated
one or one declared in a function, and a row that starts at `super()`.

Every other object keeps the rules above: a name, `self.x`, an index (`rows[0].run()`), a
conditional such as `(a or b).run()`, an operator on a name such as `(-x).run()`, and
`super().run()` itself.

**Unused code.** A method that only such a guess linked is not listed by `dead-code` as long
as the call stands in the code, as it is a [call without a known
target](#unused-code-in-python-0909).

`ledgerful index --incremental` reads the script and Python files of an older index once more.
Run `ledgerful index --analyze-graph` to rebuild the call graph.

### Written types in TypeScript (0907)

For `.ts`, `.tsx`, `.mts` and `.cts` files, the written return type of a function and the
written type of a variable say the class of an object, as
[in Python](#a-method-called-on-what-a-function-returns-in-python-0903).

**What a function returns.** `const s = make()` then `s.run()`, and `make().run()`, are a call
of `run` of the class or interface that the return type of `make` names. `make` is:

- a function, or a `const make = (..): Kit => ..`, of the file or an imported one, also
  `lib.make()` of `import * as lib`;
- a method on an object whose class is known: `client.open()` after `new Client()` or with a
  typed name, `this.db.open()`, `this.open()` in a method, `new Client().open()`;
- a method on a class, `Kit.create()`.

Up to five such calls in a row are followed, as in `this.min(1).max(2).run()`, and an `await`,
`!`, `satisfies` or `(s = make())` can stand around a part. A call
with more than five others in front of it has no target.
`?.` or `!` inside what is called, as in `a?.make().run()`,
is not followed.

**The type** is read in the file of the function, in the forms of
[a written type](#a-method-called-on-a-field-or-a-typed-name-0847): a class or an interface that
this file declares or imports, also as a type only, with `| null`, `| undefined` or arguments
`Kit<T>`. `this` is the class of the object that the method was called on. `Promise<Kit>` counts
behind `await` only; `Kit` counts with and without `await`.

**In doubt nothing is linked:** several signatures, as with overloads, that do not all name the
same class, the implementation signature included; a type parameter of the function or of its
class, also when a class has its name; a `get` accessor; a function that is assigned again; a
function inside a function or a namespace; a qualified name `ns.Kit`, a `type` alias and every
other form.

**A typed variable.** `let kit: Kit;`, `let kit: Kit | null = null` and a variable with a written
type and any value are a `Kit`, also when the code assigns `kit` again, as TypeScript checks
what is assigned. Also `kit!.run()` and `kit?.run()`. A variable with a construction as its value,
`const kit: Base = new Kit()`, stays a `Kit` while the file does not assign the name; once it
does, it is a `Base`. A variable without a written type that holds a call is followed only while
the file never assigns its name, in any function.

**Only by its class.** In TypeScript and JavaScript a method called on a construction, on a call
or on a literal (a string, template, number, `true`, regular expression, array, object or function)
has no target when the class is not sure: `new Foreign().run()`, `new this.ctor().run()` and `make().run()`
without a return type are no longer given to the only method `run` of the project.
`new Kit().run()` still goes to the class, and `require('./file').run()` to the file. An `as`
cast, `(make() as Kit).run()`, is not one of these and keeps the rules of before. `as any` and
`as unknown` say nothing, so behind them a call has no target.

**Not followed:** return types that TypeScript would infer, parameters without a type, JSDoc
types of JavaScript, and a field that is given what a function returns.

`ledgerful index --incremental` reads the script and Python files of an older index once more.
Run `ledgerful index --analyze-graph` to rebuild the call graph.

### A method called on an imported object (0911)

An application often makes a logger, a database or a client once and imports it:
`logger = Logger()` in `log.py`, then `from log import logger` and `logger.info(..)`. Such a
call goes to the method of the object's class in Python, TypeScript and JavaScript.

**The module** has to bind the name once, at its top level, and never again in the file:

- to a construction, `Kit()` in Python and `new Kit()` in a script, of a class that it declares
  or imports, also behind a module as `lib.Kit()`;
- to a written type, `typed: Kit = ..` or `const typed: Kit = ..`, as a variable of the same
  file (0847);
- to a call of a function with a written return type (0903, 0907) that it declares or imports.

The construction says the class first, then the written type, then the return type.

**The name** is followed like that of a function or a class: under another name, through a
module (`log.logger`, `pk.log.logger`, `all.logger`), given on by other modules
(`export { logger } from`, `from .log import logger` in `__init__.py`, `export *`),
`export default new Kit()`, `export { kit as default }`, and in CommonJS
`module.exports = { kit }` and `exports.kit = ..`.

**Nothing is linked** when the name is bound again anywhere in that file, in an `if`, `try`,
`for` or another block, under `global`, `del` or, in a script, by any assignment to it; when
that file or the calling file gives the method or the name another value
(`logger.info = print`, `setattr(logger, "info", print)`, `logger['info'] = ..`,
`Object.assign(logger, { info })`, or `Object.assign(logger, other)`, which can give any); when
the class is from outside the project; or when a parameter, a local or another binding has the
name at the call. A call that has a target by another rule keeps it.

**Limits.** Not followed: a write from a third file (`log.logger = other`), a module that is
one object (`module.exports = new Kit()` taken with `require`), a function that is a method
(`Kit.create()`) as the maker, a field of an imported object (`app.db.run()`), and an object
that a function makes. What replaces a method for one test only, as `monkeypatch.setattr`,
`mock.patch` and `jest.spyOn`, does not hide the method.

`ledgerful index --incremental` reads the script and Python files of an older index once more,
and builds the call graph anew, so another class in the module renews the links of the files
that import it. `watch` does not read those callers again.

### A method called on what a field holds in TypeScript (0912)

In `.ts`, `.tsx`, `.mts` and `.cts` files the written type of a field says the class of what the
field holds. With `interface Ctx { location: Location }` and `ctx: Ctx`, the call
`ctx.location.child()` is a call of `child` of `Location`.

**The field** is one of an interface, of an object type alias, of an object type written in
place (`nested: { location: Location }`), or of a class, also `constructor(private readonly
location: Location)`. Optional fields and `| null`, `| undefined` and `Kit<T>` count, as for
[a written type](#a-method-called-on-a-field-or-a-typed-name-0847). The type is read in the
file that declares the field, with that file's own imports. A type that does not declare the
field is asked through what it extends, interfaces too (their methods are still not followed
to a base).

**What is followed:** up to five fields in a row (`ctx.nested.location`, `this.ctx.location`),
`!` and `?.`, a destructured parameter or variable (`{ location }: Ctx`,
`{ location: here }: Ctx`, `const { location } = ctx`, `{ location }: { location: Location }`),
and `const l = ctx.location`. The root is a parameter or a variable with a written type, a
`const` with `new Kit()`, or a field of `this`.

**In doubt nothing:** a field that is declared twice with other types, `any`, a union of
classes, a type parameter, `Partial<..>`, `Readonly<..>`, `Pick<..>`, `A & B`, an index
signature, a getter or method of that name, a type that is not declared or imported in the
declaring file (such as a global), a destructured name with a default or `...rest`, and a
method that the calling file gives another value (`ctx.location.child = stub`,
`Object.assign(ctx.location, { child })`), for every field of that name in the file. Nor is a
variable that is taken from a field and assigned again (`let l = ctx.location; l = other`). A
parameter or field with a written type stays that type when it is assigned again, also a
destructured parameter. A link that was there before stays.

**Not followed:** a root that holds what a function returns or that is imported as an object, a
namespace type `ns.Ctx`, an object type written in place on a parameter that is not
destructured, a `const` taken from a `const` without a field, and fields of a type alias of
another form than an object.

`ledgerful index --incremental` reads the script and Python files of an older index once more,
and builds the call graph anew, so another type of a field renews the links of the files that
use it. `watch` does not read those callers again.

### Unused code in Python (0909)

Python runs much that no link shows. `dead-code` takes the following as **unknown**: not
used and not unused. Its reachability is left out of the score, so it has no factor
`unreachableFromEntrypoints`, and neither has what it calls, directly or not. With the default
threshold it is then not listed; with a lower one it can be, for its age and missing tests.

- A method, when some Python file calls `x.name()` of its name without a known target, as
  for a script. Outside functions no target is stored, so there each such call counts. `x`
  can be anything, so `os.path.join()` also covers a method `join`.
- A method that Python runs by itself: a special name of the data model or of the standard
  library, such as `__init__`, `__enter__`, `__eq__`, `__getattr__`, `__aiter__`,
  `__copy__` or `__post_init__`, and the functions `__getattr__` and `__dir__` of a module. The
  list is fixed, in `dead_code/python.rs`. A name of your
  own such as `__mine__` is not in it.
- A function or method with a decorator, as the decorator is given it and can keep or call
  it. So is a `property`, which is read and not called. These decorators do not count:
  `staticmethod` and `classmethod` (builtins), `abc.abstractmethod`, `typing.override`,
  `overload`, `final` and `no_type_check`, `functools.wraps(..)`, `cache` and `lru_cache`, and
  `warnings.deprecated(..)`; `override`, `overload`, `final`, `no_type_check` and
  `deprecated` also from `typing_extensions`. The name must be the builtin or be imported
  from there: `override` of the package `overrides` is a decorator like any other.
- A method that overrides one of a class above it, when the one above is used or is unknown by
  these rules: a call of `Base.run` can run `Below.run`. The classes above are those that the
  bases surely name, also through a mixin or from another file, for classes declared outside
  functions and classes whose name is the only one in their file. A base that is not sure is
  left out. A call from a method below of the same name, as `super().run()`, is no use of the
  one above for this. It works downwards only: a used `Below.run` says nothing of `Base.run`.

A function or method that nothing names is still listed, and so is one that only an unused
one calls. Not covered: a name that is built for `getattr`, and a method that is read as an
attribute without a call.

### A Python variable with several bindings (0905)

`coll = client.create_collection("a")`, later `coll = client.get_collection("a")`, then
`coll.add(..)` is a call of `Collection.add`. So is `kit = None` and then `if x: kit = Kit()`.

**Each binding says a class**, by the rules for one: a construction, a written type, the
[return type](#a-method-called-on-what-a-function-returns-in-python-0903) of a call, or a
[class behind its module](#a-class-behind-its-module-in-python-0904). A parameter with a
written type is such a binding, as in `def f(kit: Kit | None = None)` with
`if kit is None: kit = Kit()`. The call is linked when all of them lead to the same method.

`kit = None` says nothing and does not count; a variable with nothing else stays without an
answer. `kit: Kit = None` says a written type and counts.

**In the same run of the code** one of the bindings that say a class stands before the call.
Which binding ran last is not asked, so two classes with their own `run` stay open, also when
the code shows which one the variable has.

**Nothing is linked** when any other binding of the name is in the scope: a loop, `with .. as`,
a tuple, an import, a `def` or `class`, `:=`, `except .. as`, a `case`, `del`, `+=`, a value
that says nothing (`kit = other`), a parameter without a written type, `global` or
`nonlocal`. Of `kit = other = Kit()` only `other` has the construction.

**Limits.** A name with more than eight such bindings is not followed. For one call at most 64
bindings of names with several are asked; a row of such names, each made by a method of the
one before, or `x = x.next()`, ends without a link. Fields have
[their own rule](#a-method-called-on-a-field-or-a-typed-name-0847), and TypeScript and
JavaScript keep one binding.

`ledgerful index --incremental` reads the script and Python files of an older index once more.
Run `ledgerful index --analyze-graph` to rebuild the call graph.

### A class behind its module, in Python (0904)

`obj = schemaobj.SchemaObjects(ctx)` then `obj.table()` is a call of `SchemaObjects.table`, when
`schemaobj` is a module of the project. The rules are those of a plain name, and `lib.Kit`
stands where `Kit` stands:

- a variable `kit = lib.Kit(..)`, by the rules of
  [a method called on a variable](#a-method-called-on-a-variable-0845), and `lib.Kit(..).run()`;
- a written type on a parameter, a variable or a field, and as a return type: `lib.Kit`,
  `"lib.Kit"`, `lib.Kit | None`, `Optional[lib.Kit]` and `lib.Kit[T]`;
- a field that is given such an object, `self.db = lib.Kit()`.

The method can be [from a class above](#a-method-from-a-class-above-an-imported-one-0898).

**The module** is one that the file imports: `import lib`, `import a.b` (for `a.b.Kit`),
`import a.b as lib` or `from a import lib`, also under `if TYPE_CHECKING:` for a written type.
A package gives what its `__init__.py` passes on. A return type is read by the names of the
file of the function, and there with one dot only: `models.Kit`, not `a.b.Kit`.

**A function of a module**, `x = lib.make()`, looks the same as `x = lib.Kit()`. When the
module has no class of the name, the function's
[return type](#a-method-called-on-what-a-function-returns-in-python-0903) is asked.

**The type of a variable and of a field.** For `kit: Base = lib.Kit()` the construction comes
first, as with a plain name, so `kit.run()` is `Kit.run`. A field keeps its written type:
`self.db: Base = lib.Kit()` is `Base`, as the module can be from outside the project
(`self.lock: Lock = threading.Lock()`).

**In doubt nothing is linked:**

- `lib` is a parameter, a local, a class or an object, or the file also binds it to something
  else, or has it under `global`, `nonlocal` or `del`;
- `Outer.Inner`, and `from a import lib` where `a` has a class or a value `lib`;
- a module from outside the project, such as `np.ndarray` or `typing.Any`;
- the file assigns `lib.Kit`, `lib.Kit.run`, `Kit.run`, or `run` on the variable. As for
  [`lib.Kit.run()`](#a-method-called-on-a-class-in-python-0850), any assignment of a name `Kit`
  on an object other than `self` and `cls` counts;
- `await lib.Kit()`.

Not linked by these rules: TypeScript and JavaScript. `lib.make().run()` in one expression is
[a row of calls](#a-row-of-calls-in-python-0908). A base
written with a dot is followed by [the order of the classes](#python-classes-with-several-bases-0906).

`ledgerful index --incremental` reads the script and Python files of an older index once more.
Run `ledgerful index --analyze-graph` to rebuild the call graph.

### Python classes with several bases (0906)

A class with mixins or interfaces asks its bases in the order that Python computes (C3): for
`class D(B, C)` with `B(A)` and `C(A)` that is `D, B, C, A`, so a method of `C` comes before
that of `A`. Where the rules above give no target, the method is looked up in this order,
through all bases, also imported ones and those above them in other files. It counts for a call
on an object or on the class (`Kit().run()`, `kit.run()`, `Kit.run(x)`, a typed parameter,
field or return type) and for `self.run()` and `cls.run()` in a method of the class. A base
written as `lib.Base` counts when `lib` is a module that the file imports and binds to nothing
else. A class reached by two import names is one class. At most 30 classes of the project are
in one order.

A class from outside the project (also `Exception` or `dict` of Python itself) can have the
method, so the search ends when its turn comes: a class before it counts, one after it does
not. Its own classes above it are not read, and are taken to be from outside too: when one of
them is a class of the project, Python can ask the outside class earlier. They can decide which of two classes Python asks
next, so the order is followed only as far as the written bases of the project's classes
settle it: after `class V(Mixin, Other)` with `Mixin` from outside, `Other` is not asked.

No target is given when

- a base is not sure: bound twice, known to the file of the class only by its own
  `from a import *`, a call such as `mix(A)`, `a.b.Base` with two dots, or `lib.Base` of a
  module of the project that does not have it;
- Python refuses the order (`class X(A, B)` with `B(A)`) or the bases form a circle;
- a class of the order gives the name a value, also `self.name = ..` in one of its methods, or
  defines `__getattribute__`, or has a metaclass other than `ABCMeta`;
- a class before the one with the method has a decorator that does not keep its methods or is
  declared inside a function or a class;
- a class of the order, wherever it stands, shares its name with another class of its file;
- the name is private (`__run`) and the method is not in the class itself.

`super().name()`, constructors and the fields of a class above are as before.

### A method from a class above an imported one (0898)

`kit.run()`, `Kit().run()`, `new Kit().run()`, `self.run()`, `this.run()`, `super().run()` and,
in Python, `Kit.run(x)` can mean a class `Kit` that another file declares and that has no `run`
itself. Then the class that `Kit` extends is asked, in its own file or through the import there,
and so on, up to a limit of about 15 classes. The method goes to the nearest class that has it.

- Script: `class Kit extends Base`, also `Base<T>`, with a plain name that the file binds once.
  The class has to be declared outside any block or function.
- Python: the bases in Python's order, as for
  [`self.name()`](#selfname-clsname-and-supername-in-python-0823). An imported base that stands
  beside other bases, in any class of that file, is asked alone, without the classes above it,
  because Python can ask one of the others first. Of the classes of one file at most five are
  asked. Where this gives no method,
  [the order through all bases](#python-classes-with-several-bases-0906) is asked.

The search ends without a link at

- a class that gives the name a value, a field, a property or an accessor, also
  `constructor(private run: F)`;
- a base from outside the project, one behind `from a import *`, in a script one written with a
  dot, one written as a call (`mix(A)`), and a class name that its file binds twice;
- a private name (`__run`, `#run`);
- a script class whose prototype the file writes the name to (0900).

**A name written on the prototype** (0900). In TypeScript and JavaScript, outside any function,
class body and namespace, `Kit.prototype.run = other`, `(Kit.prototype as any).run = other`,
`Kit.prototype['run'] = ..`, the same through `const p = Kit.prototype`, and
`Object.defineProperty(Kit.prototype, 'run', ..)` take the name `run` for `Kit`, as a field
does: the classes above `Kit` are not asked for it. `Kit.prototype = ..`,
`Object.assign(Kit.prototype, ..)`, `Object.defineProperties(Kit.prototype, ..)` and a
`Kit.prototype[key] = ..` with a name that the text does not give do so for every name. Which
names these are is not known. `new Kit().run()` is never linked by the name alone (0907). A name
that is taken counts for `new Kit().run()` in any file and for `this.run()` in the class. A `Kit.run` that the index has, as after
`Kit.prototype.run = function () {}`, keeps its calls. Only the file that declares the class is
read for this.

A constructor is not looked up this way, and neither are an `interface` that extends another one
and `Kit.create()` of a script.

### A name written on a function or class (0846)

After `Card.Header = Header;`, the calls `Card.Header()`, `<Card.Header />` and
`new Card.Header()` are calls of `Header`. `Card` can be the function or class of the calling
file, or one that it imports, also through files that pass it on. No symbol is made for
`Card.Header`: the symbols of a project and their counts stay, and `Header` has more callers.
Only a call that was `UNRESOLVED` can change.

**The assignment.** It stands by itself at the top of its file: not in a function, not in a
block, and not as a part of another expression. `Card` is a function or a class that the file
declares, by the rules of [a method written on a prototype](#a-method-written-on-a-prototype-0815).
`Card.Header` is assigned once in the file, and `Card` has no method or static field `Header`
of its own. `Header` is a plain name that is declared once, is assigned nowhere, and is one
function or class of the file, or one import. An imported `Header` is followed as any import,
also through files that pass it on, with the same limit of 8 files, so a circle of files ends.

**What is linked.** A function is linked from every form above. A class is linked only by
`new Card.Header()`, to its constructor, or to the class itself when it surely declares none,
as for `new Kit()`.
`<Card.Header />` of a class is not linked, as `<Kit />` of a class is not. A value use such as
`register(Card.Header)` is linked where it is for `Card.Header = function () {}`: only when
`Card` is a module to the calling file, as after `const Card = require('./card')`.

**Never a guess.** A namesake `Header` in another file is never chosen. Not read:
`Object.assign(Card, { Header })`, `Card.x = other.y`, `Card['Header'] = Header`, `static
Header = Header`, an assignment inside a function or a block with a condition, a `Card` that
a call makes (`memo(..)`, `forwardRef(..)`), a `Card` that the assigning file imports, an
alias of `Card`, `ns.Card.Header` through a namespace, and a `Header` that is a variable
with a class, `const Header = class {}`. In the file of `Card` itself a call of
`Card.Header` stays unlinked when any function of that file declares or assigns the name
`Card` again; other files keep their link.

### A function of a namespace (0900)

In TypeScript `errors.make()` is a call of the function that the namespace `errors` exports as
`make`: `export function make` or `export const make = () => ..`. `errors` can be a namespace
of the calling file, or one that it imports, also through files that pass it on. No symbol is
made for `errors.make`: `make` has more callers.

**Never a guess.** All of this has to hold:

- `namespace errors` is written once in its file, directly in it;
- that file declares no class, function, enum or variable `errors`, imports no value of that
  name and assigns nothing to it;
- the namespace declares `make` once, and the file declares no other function `make`, as the
  index has one entry for all functions of one name in a file;
- the file assigns nothing to `errors.make`, the namespace assigns nothing to `make`, and
  there is no `Object.assign(errors, ..)`, `Object.defineProperty(errors, ..)` or
  `errors[key] = ..` with a name that the text does not give.

Not read: a nested namespace and `namespace a.b`, `declare namespace`, `export import`,
`export let` and `export var`, and a namespace that is merged with a class, function or enum.

In the file of the namespace, `errors.make()` is linked when no other rule gives it a target and
the name `errors` there means the namespace. A handed-over `list.map(errors.make)` is linked
only in a file that imports `errors`.

### `this.name()` and `super.name()` (0816)

In TypeScript and JavaScript `this.name(..)` and `this.#name(..)` go to the method `name` of
the class around the code: in a method, a constructor, a getter or setter, a field value or a
static block, also inside an arrow function there. A `function` inside has its own `this`, and
so have a method of an object literal and a field whose value is a `function` expression: they
are not linked. In a static method, a static field value and a static block `this` is the
class, so only a static method is meant; elsewhere only one that is not static. A field that
holds a function is a method here. A getter, a setter, overloads, and a static and another
method of one name share one entry in the index, and the link goes to that.

When the class has no such method, the class that it `extends` is asked, and so on for at most
five classes. `super.name()` starts there. A script name that the file writes to the prototype
of the class stops `this.name()` there, see
[A method from a class above an imported one](#a-method-from-a-class-above-an-imported-one-0898).
This works for a plain name after `extends` that

- the file declares as a class, or
- an import or a `require` gives, followed as [a method of a class](#a-method-of-a-class-0818).
  When that class does not have the method, it can come
  [from a class above it](#a-method-from-a-class-above-an-imported-one-0898). A static
  method of the class after `extends` is not told apart from another one.

`extends React.Component`, a call such as `extends mix(A)` and a parameter or variable after
`extends` are not followed, and neither is a name that the file binds more than once, in any
scope and in any way (0822). A field of the name without a function, also one that a
constructor parameter such as `private save: F` makes, ends the search. The method that the
code names is the target, even when a subclass can override it. Assignments such as
`this.name = ..` are not read, so a method of a base class can be linked although the object
has its own function of the name.

A [method written on a prototype](#a-method-written-on-a-prototype-0815) and a static function
`X.name = function () {..}` have the same rules with `X` as their class; an arrow function
written so has no `this` of its own. A method of a class expression has no class name in the
index, and `this.name()` in it is not linked, nor is it in an object literal other than that of
`X.prototype = { .. }`.

A method handed over, `on('x', this.name)`, and `this.name.bind(this)`, `.call(..)` and
`.apply(..)` are [uses of it](#a-function-handed-over-by-name-0797). Private methods and
private fields with a function now have entries in the index, such as `A.#name`; they are
never public.

A call that these rules do not link stays unlinked: `this.name()` never goes to the only method
of that name elsewhere. The exception is a call whose `this.` is not written so, as
`this?.name()` or with a line break before the dot: without a method of the class it is still
read by its name alone, as before.

`index` and `index --incremental` build the call graph anew, also when only the file of a base
class changed. `watch` does not read the callers again: a method added to a base class is
linked with the next `index`, and so is a call when the file between, `export { Base } from
'./base'`, gives out another class.

`ledgerful index --incremental` reads the script files of an older index once more. Run
`ledgerful index --analyze-graph` to rebuild the call graph.

### `self.name()`, `cls.name()` and `super().name()` in Python (0823)

`self.name(..)` goes to the method `name` of the class around the code when `self` is the first
parameter of a method of that class, whatever its name, so also `cls.name(..)` in a
`@classmethod`, in `__new__` and in `__init_subclass__`. A function, lambda or comprehension
inside the method that does not bind the name again is read the same way. The code of a
default value, a decorator or a class body is not.

`super().name(..)` starts above the class. Without arguments it has to stand in the method
itself. `super(Kit, self).name(..)` of the class around the code can also stand in a function
inside the method. `super().__init__(..)` follows the rules of
[constructors](#constructors-0822) first, and where they name no class those of this section:
of several bases the first, and also a base of the file with a decorator. A call on `super()` is never linked by its name alone, so
it no longer goes to the method that makes it.

A method that is read and not called, inside a method, is a
[use of it](#a-function-handed-over-by-name-0797), as in `Thread(target=self.run)`,
`cls.name` or `super().name`. The places are those of a plain name handed over in Python: an
argument or keyword argument, what is assigned or returned, an item of a list, tuple, set or
dictionary, an operand of `and`, `or`, a comparison or another operator, a branch of
`a if c else b`, the body of a lambda or comprehension, and after `yield` or `:=`.
The rules below are those of a call. `self.name.other`, `self.name[..]`, the target of an
assignment or of `del`, a condition alone (`if self.name:`), `not self.name` and what a `for`
walks are no use.

When the class has no such method, the classes above are asked as for
[`this.name()`](#thisname-and-supername-0816): at most five, those of the file first, then a
base that `from .. import` gives and the classes
[above it](#a-method-from-a-class-above-an-imported-one-0898). `Base[T]` is `Base`. A base of the file
has to be declared above the class, outside functions and classes or beside the class.
As for a constructor, a base whose name the file binds to anything else, in any scope, is not
followed.

`ABC`, `Generic[T]` and `Protocol` do not count as bases when the file imports them from
`abc`, `typing` or `typing_extensions` (0898). With several bases, what the file alone says is
Python's order when every class above is in the file and none is met twice, and else only up
to the first base of the first such class. `self.name()` and `cls.name()` then go on to
[the order through all bases](#python-classes-with-several-bases-0906). `super().name()` does
not, because the next class depends on the object.

A name is not linked when it can hold something else:

- a method of the class, or of a base of the file, assigns `self.name` (this does not
  concern `super()`), or the file assigns `Kit.name`;
- the class body assigns `name`, also as `name: Callable`, in `__slots__`, by an `import` or
  as a nested class;
- the method is a property: a decorator with `property`, `lazy` or `reify` in its name, or
  `setter`, `getter` or `deleter`. Every other decorator is taken to wrap the method, which
  stays one: `@classmethod`, `@staticmethod`, `@abstractmethod`, `@overload`, `lru_cache` and
  any not listed here.

A name such as `__name` is changed by Python, so only the class itself is asked. A method
that is defined twice in a class, in `if` and `else` or as overloads, has one entry in the
index and is linked. Two classes of one name in a file give no link to their methods. The
methods of a class with a decorator, such as a dataclass, are linked. The method that the
code names is the target, even when a subclass can override it.

Not linked:

- a call in a `@staticmethod`, or after the name of the object was bound again;
- `self.name()` in a metaclass, which is a class with a base `type` or one whose name ends
  in `Meta` or `Metaclass`, and in a class with `__getattribute__`;
- `type(self).name()`, `self().name()` and `getattr(self, "name")()`. `Kit.name(self)` is a
  [call on a class](#a-method-called-on-a-class-in-python-0850);
- `self.other.name()`, unless the class of the field `other` is known (0847, above);
- a method of a base from outside the project, such as `unittest.TestCase`, and of a base that
  `from a import *` gives. `self.assertEqual()` of a test class therefore has no target;
- `super().name()` with a base written with a dot, or one of a class above an imported base
  that stands beside other bases;
- `super(Other, self)` with another class than the one around the code;
- the `self` of a method that a method of a class written inside it uses.

Not seen: `setattr`, `self.__dict__`, an assignment to the object from outside the class, and a
metaclass that only an imported base has. In an imported base only the entry `Base.name` of its
file is read, so a property there is linked, also when it is only read, and so is a name that
its file also assigns.

`index` and `index --incremental` build the call graph anew, also when only the file of a base
class changed. `watch` does not read the callers again, as for `this.name()`.
`ledgerful index --incremental` reads the Python files of an older index once more. Run
`ledgerful index --analyze-graph` to rebuild the call graph.

### Constructors (0822)

`new Kit(..)` in TypeScript and JavaScript is a call of `Kit.constructor`, and `Kit(..)` in
Python a call of `Kit.__init__`, when the code surely names one class of the project that
declares it. A Python class that declares `__new__` and no `__init__` is a call of `Kit.__new__`
(0902); with both it is `__init__`. A change of the constructor then names its users. A class
without a constructor is [linked itself](#objects-of-a-class-without-a-constructor-0899).

The class is found by the rules that exist:

- a class that the file declares;
- what an import or a `require` gives, also under another name, as default, as
  `module.exports` and through files that pass it on, as for
  [a method of a class](#a-method-of-a-class-0818);
- `new ns.Kit()` with `import * as ns` or `const ns = require(..)`, and `lib.Kit()` of an
  imported Python module. In Python `from a import Kit [as K]`, also through `__init__.py`.

A class of the calling file that has no constructor of its own uses the one of the class that
it extends, within the limits of [`this.name()`](#thisname-and-supername-0816): at most five
classes, and of an imported base only its own constructor. `super(..)` in a constructor of a script is a call of the
constructor above, and so are `super().__init__(..)` and `super(Kit, self).__init__(..)` of
Python, which never lead to a `__new__`. With several bases beside `object`, `ABC`,
`Generic[T]` and `Protocol` the first one is asked, as for
[`super().name()`](#selfname-clsname-and-supername-in-python-0823).

An imported class is linked to a constructor only when it declares one itself and the rules
below allow it: a class with a decorator or a `metaclass=` that they do not accept is not
linked at all. Without a constructor of its own it is
[linked itself](#objects-of-a-class-without-a-constructor-0899), so that a changed field or
its removal still names who makes it.

For a class of the calling file, and for the base class of every `super` call, the file may
bind the name only once, in any scope and in any way, and in Python not inside a function: a second class, a variable, a
parameter, an import, a loop or an assignment of that name anywhere in the file gives no
link, also where the code means the class.

Not linked:

- a name that a parameter, a local or another binding has there;
- a class expression (`const K = class {}`), a class inside a function or a class
  (`Outer.Inner()`), and a `declare class`;
- a name that two classes of one file have, or that the file assigns again;
- `new a.b.Kit()`, `new this.constructor()` and `new (f())()`;
- in Python a class with a written `metaclass=` other than `ABCMeta` (0905), a class without
  an `__init__`
  whose `__new__` is a value that is given the name (`__new__ = make`) or stands in an `if`,
  a `try` or the like, and a name that only `from a import *` gives.

Not linked to a constructor: in Python a class with a decorator other than `dataclass`,
`dataclasses.dataclass`, `total_ordering`, `functools.total_ordering`, `final`,
`typing.final` or `runtime_checkable` (also of `typing` and `typing_extensions`); a
`dataclass` without a written `__init__`, and a class below it, since the `__init__` that
Python writes hides those above (with `init=False` it writes none, and the `__init__` of a
base is then missed; a `__new__` of its own or below it still counts); an enum, whose call looks a value up; and a class without a constructor that has
several bases or a base written with a dot (`lib.Base`). Without a constructor of its own it
can be [linked itself](#objects-of-a-class-without-a-constructor-0899). An enum is a class with
a base whose name ends with `Enum`, such as `enum.Enum` or `StrEnum`, or is `Flag` or
`IntFlag`, and a class below one in the same file, unless the base has another decorator than
those above (`@unique`) or a written metaclass other than `ABCMeta`. `super().__init__()` in a
class with an enum as its base is linked as in any class. A `super().__init__()` with an imported base that has a decorator stays unlinked. A
base `Base[T]` is `Base` (0823).

A metaclass that a base class has is not seen, and neither is a constructor that returns
another object. Outside the scope: JSX tags of class components, `Reflect.construct`, Java,
C and C++, `cls(..)` and `type(self)(..)`. A link that a call already had stays: `new load()` of a function
is a call of the function. A `super().__init__()` whose base is not known is not linked
(0823).

`index` and `index --incremental` build the call graph anew, also when a class gains or loses
its constructor or its base. `watch` does not read the callers again: it drops the link of a
constructor that is gone, and a new constructor, or a class that now has another decorator, is
seen with the next `index`.

`ledgerful index --incremental` reads the script and Python files of an older index once more.
Run `ledgerful index --analyze-graph` to rebuild the call graph.

### Objects of a class without a constructor (0899)

`Order(3)` in Python and `new Order()` in a script are linked to the class `Order` itself when
no constructor was found by the rules above and the code surely names one class of the project
that declares none: a dataclass, a model with fields, an exception, a class with fields only.
The class is found as for a constructor, also outside any function (`FIRST = Order(1)`). In
Python a decorator is accepted that keeps the methods of the class, such as `@dataclass`.

A change then names who makes such an object (`Structurally coupled: make makes Order`), but
only when the own part of the class changed: its first line with the bases, its decorators, its
fields and other statements. An edit, a new or a removed method inside the class gives that
reason to the callers of that method only, also when it is the first one of a class with only
`pass`, `...` or `{}`. A class inside the class belongs to the other statements. Code outside any
function that makes the object is told as `app.py uses Order`.

Limits:

- A call has one target. When a class of the calling file gets its constructor from a class
  above and that is found, the link goes there, and a changed field of the class below names
  nobody. So it is for a field of a class that declares a constructor.
- An imported class that gets its constructor from a class above is linked itself.
- When the class is removed, see below for who is told. A class inside another class or a
  namespace is not looked for, and nor is code outside any function. A class of the calling
  file that had its constructor from a class above was linked there, so an index from before
  the edit does not have it.
- Not linked: a class with a `metaclass=` or a decorator that is not accepted, a class with a
  namesake in its file, and a `declare class`. A Python class with `__new__` goes
  [to it](#constructors-0822) or nowhere, and an enum with a constructor is not linked.
  `super(..)` and `super().__init__()` never lead to a class.
- Code that only names the class, as in a type or `isinstance`, makes no object.

When a class is removed or moved to another changed file, the functions that still make an
object of it are told, as the callers of a removed function are (0901): `Order()`,
`models.Order()`, `new Order()` and `new m.Order()` (`Structurally coupled: by_module makes
Order`). Their edges in the blast radius have evidence that starts with `target_removed:`. An
index from before the edit has them linked to the class or its constructor, and a newer one
has the name as written, which counts only when it says which class is meant. A class whose
constructor went with it is told once, by the name of the class. With an index from before the
edit, `super(..)`, `Base.__init__(self)` and an object of a class below that had its constructor
from it name the constructor, and so does everybody who makes an object of a moved class that
has one; a newer index can miss the first three. A file that still has the name, from an import,
a variable or a function of the same name, has removed no class for its users. A file can also
be told with `Imports a name that is gone`.

A call on an expression in Python, such as `Value().size()` or `rows[0].size()`, never goes to
a plain function `size`, also when that is the only function of the name or an imported one.
Since [0908](#a-row-of-calls-in-python-0908) a call on a call or a literal goes by its class
only.

`ledgerful index --incremental` reads the scripts and Python files of an older index once more
and builds the call graph anew.

### A module that is one function (0814)

`module.exports = ..` with a function value, as a statement or as the value of a variable
outside any function, also in a chain such as `exports = module.exports = ..`, gives a public
function of the file. One in an argument, an object
or the condition of an `if` or a loop is not read.
It goes by its own name, `function load() {}` there, or else by `default`. It is `default`
too when the file declares a function `load` outside any function or gives one out as
`exports.load = ..`. With its own name its qualified name is the path and that name, such as
`lib.load.load` in `lib/load.js`; as `default` it is that of `export default`. Of several such
assignments the last one counts, also of two branches. A later
`module.exports = { .. }` that is in no branch leaves none, while `module.exports` itself,
`Object.assign(module.exports, { .. })` and `module.exports || { .. }` (or `??`) keep it. A wrapped call,
`module.exports = wrap(function () {})`, gives none. The own
name means this function inside the expression only, where calls of it are recursion. A
call by name from elsewhere never means it.

A file that takes the module as a value reaches the function under any name:
`const x = require('./lib/load')` then `x()`, `new x()`, `<X />` or `map(x)`,
`import x from './lib/load'`, and `require('./lib/load')()`. The same holds for
`module.exports = load;` with a function `load` that the file declares outside any
function. The path must lead to one file: with both `load.js` and `load/index.js` a relative path
gives no link this way, while an alias such as `@/lib/load` means the file. There is none
either when `module.exports` can be something else in a branch.
`const { x } = require(..)` never means the module, and `x.name()`, also `x.default()`,
keeps the rules of [A call through a module](#a-call-through-a-module-0803). A `require` inside a function is
a local value there, followed as under
[An import under another name](#an-import-under-another-name-0817).

`watch` does not read the callers again. When a file is another function now, the links
that went to the old one are dropped and come back with the next `index`.

In `.tsx`, `.jsx`, `.js`, `.mjs` and `.cjs` files `<Row />` is a call of `Row` and `<ui.Box>` one of
`ui.Box`; a name with a small first letter is an HTML element. A
tag is linked only to a function that the same file declares or imports: from a
relative path, or from an alias as described under
[A plain call and its import](#a-plain-call-and-its-import-0760). A package (`next/link`, `antd`) is not followed, unless
its specifier is the end of such a path too. A tag with a dot (`<ui.Box />`) is linked only
where `ui.Box()` would go through an import of `ui`, see
[An import under another name](#an-import-under-another-name-0817). A value such as `const Row = styled.div` or `memo(..)`, and a class
component have no function to link to. Such a tag stays `UNRESOLVED`. Minified scripts are
not read, and a function in a `.min.js`, `.min.mjs` or `.min.cjs` file is never the target of a call (0785).

### A function handed over by name (0797)

In Rust, TypeScript, JavaScript and Python a name that stands as a value inside a
function gives an edge like a call, with the evidence `value:<name>`: an argument, a
field or property value (also `{ handler }`), an item of an array or tuple, what is
assigned, defaulted or returned, the last expression of a block or arrow function,
`&f`, `f as T`, a side of an operator, a branch of `? :`, `if` or `match`, a JSX
attribute `{f}`, and a decorator `@f`. Names in types, patterns, imports, exports, keys, labels, member names
after a dot, and macros that are not read (above) are not. `this.name` of a script (0816) and
`self.name` of Python (0823) are, when they mean a method of the class. A path to a function of a
module, `lib.f`, is one (0803, below). A parameter or local
variable of the name wins, as for a call.

Such an edge is stored only with a sure target, and no name without one is stored:

- a bare name is a function, never a method, that the same file declares or that an
  import of the file names, by the rules of a JSX tag (above) and, in scripts, of
  [An import under another name](#an-import-under-another-name-0817). A Rust `use` has to
  lead to the function: step 3 of [A plain call and its import](#a-plain-call-and-its-import-0760),
  the only function of the name, is not taken, and a glob import names nothing;
- a Rust path (`module::f`, `Type::f`, `Self::f`) is linked when the steps below find
  exactly one function or method for it.

A function has one edge to a target: where it also calls it, the call is that edge.
`watch` deletes such an edge when its target goes away or becomes less visible; a call
or use of a function that only gets more visible is kept (0801). It
does not add one when a target appears later; the next `index` does. Left out: methods
that a foreign trait or interface asks for.

A Rust function that only an attribute names is handed over too (0807), with the line of
the path. It is read by the rules above, from the inline module that the attribute stands
in, and `Self` is the struct or enum of the attribute:

- serde: the string of `default`, `skip_serializing_if`, `serialize_with`,
  `deserialize_with` and `getter`; `with = "m"` names `m::serialize` and `m::deserialize`;
- clap (`arg`, `clap`): a path after `value_parser`, `default_value_t`,
  `default_values_t`, `default_value_os_t`, `default_values_os_t` or `action`, also when
  the value starts by calling it (`default_value_t = jobs()`);
- both also inside `cfg_attr`.

Other attributes and keys are not read. A macro, a closure, a method of a value and a
path that starts with a common type of the standard library (`Vec::new`) give nothing.

### Uses outside any function (0798)

A call or a name with no function around it, such as the value of a constant, a
`Deno.test(..)` block, `app.use(limiter)`, a decorator (`@cached`) or the last line of a script, is a use by the
file. It is stored in the table `file_uses`, one row for each file and function, with
the line and the evidence; a call wins over a name. A callback that the index has as a
function or a test of its own keeps its own edges.

Only a sure target is stored. A name follows the rules above. A call without a path,
`new X()` included, goes only to what the file declares or imports, never to the only
function of that name in the project; a method call of a value is stored only when the
resolver is sure of it. There is no row for a function that the same file defines inside
another function, also inside a callback. What a script or module only gives out
(`export default { a }`, `module.exports = { a }`) is no use.

`dead-code` takes such a function and what it calls as reachable. A change of it names
the file in the reason `Structurally coupled: <file> uses <function>` (or the class that it
makes an object of, 0899), in
`structuralCouplings` and in the files of `blastRadius` to look at; there is no edge in
`blastRadius`, which needs a calling symbol. `ask` lists the file as a caller. The rows
of a file go with the file, and the rows to a function go with the function.

Language call extractors receive a `&[Symbol]` slice (real qualified names from the index),
but extractors do not yet consume that slice — plumbing is live for a future consumer.

## A plain call and its import (0760)

`use crate::a::load;` then `load()` goes to the `load` that the import names,
even when other files have a `load`. An `as` import looks up the original name.
Only functions that are not methods are candidates. Implemented in
`src/index/resolve/imports.rs`.

**Rust.** `crate` is the crate of the calling file by Cargo's layout: `src/`,
each `src/bin` program, and each program in `tests`, `benches` and `examples`
(a folder with a `main.rs` is one program; files of the folder itself that no
such program holds share `crate::`). `self` and `super` are read as for imported
types above, and a child module needs its `mod` line in the file. The `[lib]`
or package name in `Cargo.toml` leads to the library of the package, and the
name of a `path` or workspace dependency to the library of that package.

1. The module of the import declares the function: that one. Declared twice:
   `AMBIGUOUS`.
2. Otherwise a `use` of the name in that module is followed, through up to four
   files.
3. Otherwise (`pub use child::*`, a `#[path]` module, a macro): the only function
   of that name in the index; of several, the only one below the named module;
   else `AMBIGUOUS`.

`std`, `core`, `alloc`, `proc_macro` and a dependency of the `Cargo.toml`
without a `path` are other crates: the call is `UNRESOLVED`, also when the
project has a function of that name. A dependency replaced by `[patch]` counts
as another crate.

**TypeScript and JavaScript.** `import { name } from './module'` (or `../`)
goes to the function in that file, or below the folder of an `index` file. Of
several files, the first of these is meant: the path as written, the path with an
extension (`.ts`, `.tsx`, `.mts`, `.cts`, `.js`, `.jsx`, `.mjs`, `.cjs`) and the
`index` file of the folder. `./x.js` and `./x.jsx` also lead to `x.ts` or `x.tsx`, `./x.mjs` to
`x.mts` and `./x.cjs` to `x.cts`: from a TypeScript file before the path as written.
**Python.** `from module import name` does the same for `module.py` or
`module/__init__.py`, beside the calling file or (for an absolute module) at the
top of the repository. An absolute module that is in neither place is any file
whose module path ends so (`deep` for `src/py/deep.py`); without one, and for a
missing relative module, the call is `UNRESOLVED` (0799).

In scripts also (0788):

- An import from an alias (`@/ui/Row`, `@ui/Row`, `ui/Row`) goes to the function in the
  file whose path has that end, else in the folder with that end. `tsconfig.json` is not
  read. When several match an alias that starts with `@/`, `~/` or `#/`, only the calling
  file's own project counts: the folder that its `src` is in, or the nearest one with a
  `package.json`, `tsconfig.json` or `jsconfig.json`. The alias stands for the `src` of
  that project, else for the project's folder, else for the only other folder in it that
  fits. When two folders are possible, or only other projects have a match, the call is
  `AMBIGUOUS`. A file goes before a folder of the same name beside it. A package with a path, such as `firebase/auth`,
  reads like an alias: it is followed when a file of the project ends so.
- A relative path that leads to no file is `UNRESOLVED` (0799). So is a package from
  outside: one that is no alias (`@/`, `~`, `#`, `$`, `@name`) and whose name is that of
  no `package.json`, folder or script of the project.
- A default import goes to what that file gives out as `default`, see
  [An import under another name](#an-import-under-another-name-0817). When that does not say which
  function it is, it goes to the function of the same name in that file.
- A call of a function imported from a module of Node (`node:path` or `path`) is
  `UNRESOLVED`, also when the project has a function of that name.
- Any other specifier of the project, such as a package of the same repository,
  leaves the lookup by name.
- `require('./module').name()` and `(await import('./module')).name()` go to the function
  of that module.
- Any other `expression.name()`, as in `page.locator(..).count()`, goes to a method of a
  class or of a prototype only, within the [limit for names of built-ins](#a-method-of-a-class-0818):
  not to a plain function, nor to one held in a plain object.
- Without an `import`, code outside tests is not linked to a function of a test file.

**A value of the name (rule 1).** When the name of a plain Rust, TypeScript or
Python call is a parameter or a local variable there, the call goes to that
value. The row is stored as `DYNAMIC` and `UNRESOLVED` and is never linked,
also without an import; `dead-code` still counts the name as a possible use. The one
exception is a script local that a `require` gives, see
[An import under another name](#an-import-under-another-name-0817).
Rust: a parameter of the function or of a closure around the call, or a `let`,
`if let`, `while let`, `match` or `for` pattern in scope; a nested `fn` sees
none of its outer function's. TypeScript: a parameter, or a `const`, `let` or
`var` inside an enclosing function, but not a nested `function name() {}` or
`const name = () => ..` (or a generator or function expression, see
[Which script values are functions](#which-script-values-are-functions-0802)),
which are functions of the file. Python: a parameter or an
assignment in an enclosing function, except a `global` name or a nested `def`.

More bindings count from 0801 on. TypeScript and JavaScript: `for (var name of ..)` and
`for (var name in ..)` for the whole function; a `class`, `enum` or `namespace` of a
block; the own name of a named function or class expression, inside it. `new Name()`
of such a local class is not linked either, also not to its constructor. Python: the names that a `case` pattern
captures, not a dotted name, the class of `Point(..)` or the keyword of `a=name`; and
`import name` inside a function. After `from m import name` inside a function, a call
there follows the import, never a function of the calling file.

Outside any function Python runs from top to bottom. There `name = ..` and the variable
of a `for` count after the statement, `with .. as name` from its block on, and
`except .. as name` inside its clause, until the next import of the name. Only a
statement that always runs counts (not one inside `if` or `try`), except for the two
`as` clauses, whose own block always counts. The name keeps its link when the module has
a `def` or `class` of it, also under `if` or `try`, when the value is made from the name
(`f = wrap(f)`) or is an attribute (`f = m.f`), and inside a function.
Calls in the arguments of a Rust macro are read when the arguments are expressions
(0793): assertions, `print`, `format` and `write` macros, `vec`, `dbg`, `panic`, `todo`,
`unimplemented`, `unreachable`, `join`, and `anyhow`, `bail`, `ensure`, `miette` and
`prop_assert`; of `matches!` and `assert_matches!` only the first argument. Any other macro, such as `json!`, `select!` or one of the
project, is not read, nor is one that does not parse as a call.

The import does not decide, and the lookup by name below stays, when:

- the calling file declares a function of that name itself;
- two `use` declarations of the file bind the name to different paths, even two
  spellings of one path (`crate::a::load` and, in `mod tests`, `super::load`);
- the name comes only from a wildcard import;
- a Rust path starts with something that is neither a module of the file, a
  dependency nor the package itself, or with a name that another `use` brought;
- a script import leads to a file of the project that has no such function and does not
  say which one it gives out under the name (see
  [An import under another name](#an-import-under-another-name-0817)); a Python import only when that file itself imports or
  assigns the name, has a star import of the project or a `__getattr__`. Otherwise
  the Python call is `UNRESOLVED` (0799).

A `[lib] path` outside `src/`, or in a subfolder of it, is not read as a crate
root: imports of that library fall to the lookup by name or to step 3.

A change of only a manifest builds the call graph again with the next
`ledgerful index --incremental` when it changes what is read from it (0872).
From a `Cargo.toml` that is the package and `[lib]` names, the folder of
`[lib] path` and the dependency names with their folders; from a `package.json`
its name, and that it is there; from a `tsconfig.json` or `jsconfig.json` only
that it is there. A new version number builds nothing. The post-commit hook does
not build the call graph for a manifest alone.

Bindings are stored for a whole file. A `use` inside one function therefore
also decides a call of that name elsewhere in the file.

## A name the file is given (0799)

In Python, TypeScript and JavaScript a plain call reaches another file only when
the calling file imports the name. So `enumerate(rows)` is no longer linked to
the one `enumerate` that some other file of the project defines. A call without
a target is `UNRESOLVED`.

These count as an import and are followed like one:

- an import of any form that the index reads, also inside a function, a `try` or
  `if TYPE_CHECKING`, and `import x = require(..)`;
- `const { a, b: c } = require('./m')`, `const a = require('./m').a` and the same
  through a variable that holds the module, also an `import * as m`;
- `export { a } from './m'`, and `const { a } = load('src/a.ts')`, a loader of
  the project's own that takes a path;
- in Python `f = m.f` of an imported `m`, outside any function or for a `global`, also
  as `f, g = m.f, m.g` and `f = m.f if fast else None`.

A Python file can take a name from several places, as with `try: from fast import f`
and `except ImportError: from slow import f`. The first place that has the function,
in the order of their names, is taken; of more than 16 others the rest is not read.

`const a = require('./a')` and a new name (`const b = require('./m').a`) reach
only a function of that file: never one elsewhere that shares the name. Only
`const a = require('..')` of the `index` file at the top of the repository is looked
up by name when that file has no function `a`. A name
assigned from anything else, such as `f = make()` or `const f = window.f`, is
given nothing.

A call is linked without an import in three cases:

- a Python star import of a module of the project, or a write into `globals()`, for
  any name that is not built into Python 3.13. `from itertools import *` brings in
  nothing of the project;
- scripts of one page: the calling file and the file of the function have no
  `import`, `export` or `require`;
- a TypeScript `declare const` or `declare function`.

A name that a test setup, a bundler or a build tool adds to every file, without
an import, is not seen, so such a call has no target.

`watch` removes a link between scripts of one page when the file of the function
becomes a module. It does not add links to unchanged files.

## A call through a module (0803)

In Python, TypeScript and JavaScript `lib.work()`, `map(lib.work, [])`, `@lib.dec` and
`@lib.dec(1)` go to the function of a module of the project, also outside any function,
when the name in front is that module where it stands. These bind a module:

- Python: `import lib` and `import pkg.lib as pl`; `import pkg.lib` for `pkg.work()` and
  `pkg.lib.work()`; `from pkg import lib` and `from . import lib as rel` when `lib` is a
  module;
- scripts: `import * as ns from './m'`, `import ns = require('./m')` and
  `const ns = require('./m')`; and a name that a file gives out with
  `export * as ns from './m'` (0900), so `import { ns } from './barrel'` is that module.
  `export type * as ns` gives nothing.

The function can be declared in the module or taken by it from elsewhere: a Python
`from` import, `f = m.f` or star import, `export .. from`, `export * from`,
`module.exports = { f }`, `exports.f = ..`. It is found by these statements, never by
the name alone. A later statement takes the name from an earlier one, and one in an `if`,
a `try` or a `with suppress(..)` is one more way, as is each value that a script gives a
variable. Two different functions, or a value that nothing tells, give
no link. When one way leads out of the project, as `import fast_accel as m` with
`except ImportError: import slow as m`, the other one counts. In Python a function of the
file itself goes before one that it takes in a branch.

Any other binding of the name wins: a parameter, a local, a class, a function or an
assignment. A module or a class body of Python is read from top to bottom, and a name
that is a module in one branch and something else in another is none after them; a function
sees all bindings of the names around it. In a script a name that is assigned to
anywhere is no module.

Python finds an absolute module beside a script, at the top of the repository, or in the
one source folder that has it (a module of one name only in `src`). A module of the
standard library is never one of the project. A script path is relative, or an alias
that starts with `@/`, `~/` or `#/`.

Not followed, so the call stays as without this section:

- a class through a module (`lib.K()`), and methods of values (`k.meth()`);
- `import ns from './m'` and `import { ns } from './m'` when `m` does not give that name as a
  module, `require('./m').sub` as a module, and packages;
- `__all__`, `__getattr__`, `sys.path` changes and what is bound at run time;
- a function that a module assigns inside a function;
- a `tsconfig` alias of another form.

The rows that say what a module gives are in `file_bindings` with the kind
`given_out`. `index` and `index --incremental` build the call graph anew. `watch` reads
only the changed files again: when a module between changes and the old function stays,
the old link stays until the next `index`, as for any link behind an import.

## An import under another name (0817)

In TypeScript and JavaScript a name that an import gives goes to the function that the other
file gives out under the imported name, `default` included, whatever the importing file
calls it. After `import run from './load'`, `run()` calls the function that `load.js` gives
out as `default`. This holds for a call, `new run()`, a tag `<Run />` and a handed-over
`list.map(run)`, also outside any function, and for these imports:

- `import run from ..` and `import { default as run } from ..`;
- `import { load as run } from ..`, also without `as`;
- `const { load: run } = require(..)`, also without the new name, and
  `const run = require(..).load`, inside a function too.

A `require` or `await import(..)` inside a function or a block gives a local, and a call of a local is otherwise
[never linked](#a-plain-call-and-its-import-0760). It is linked when every binding of the
name there takes it from a `require` and the file assigns to the name nowhere. The row is
then stored as that of an import of the file, not as `DYNAMIC`. This also holds for
`const run = require(..)` of a module that is
[one function](#a-module-that-is-one-function-0814). Not linked: a `let` that is assigned
later, and `const run = x ? require(..).load : null`.

The function is found by what the other file writes, as for
[a call through a module](#a-call-through-a-module-0803):

- `export default` with a function or arrow function, with or without a name;
- `export default f` and `export { f as default }`, with `f` declared or imported there;
- `export { a as b }`, `export { default } from ..` and `export { a as b } from ..`;
- `export * from ..`, which does not pass on `default`;
- `module.exports = { a: f }` and `exports.a = ..`.

So a function of the other file that only shares the local name, such as a private `run` of
`load.js`, is not the target.

The other rules of this page apply when these statements do not give one sure function,
among them:

- `export default memo(Button)` or another wrapped value, an object, a class;
- a name that two `export *` give with different functions, files that only pass a name to
  each other, two different functions of two branches;
- a path that leads to no file or to two, a package, a path alias other than `@/`, `~/` and
  `#/`;
- `default` of a file whose `module.exports` is one function or class, which has
  [its own rules](#a-module-that-is-one-function-0814);
- a parameter or a local of the name, and a name that the file assigns to anywhere.

Those rules can go by the local name. So `import Button from './button'` stays linked to the
function `Button` of a file that gives out `memo(Button)`.

`<ns.Row />` goes where `ns.Row()` would through an import of `ns`: to the function `Row` of
a module (`import * as ns`), or to the method `Row` of an imported class or function. A tag
of a member of an imported plain object, `<Kit.Header />`, is not linked.

`watch` does not read the importing files again. When a file gives out another function under
the same name, their links follow with the next `index`.

`index` and `index --incremental` build the call graph anew. `watch` does not read the
callers again: when a file gives out another function under a name and keeps the old one,
links to the old one stay until the next `index`.

## Go calls (0863)

### `package.Function()`

A call through an import, also `package.Function[T]()`, goes to the function of that
package.

- **The folder.** The `module` line of each `go.mod` of the project gives the module
  paths. The import path leads to a folder of the module whose path is the longest start
  of it; of two modules with one path, the one of the calling file. A folder below
  another `go.mod` is not part of a module. `replace`, `go.work` and vendored copies are
  not read. A path that leads to no folder with an indexed `.go` file is from outside and
  stays unlinked.
- **The name.** The alias of the import, else the name in the `package` line of the
  folder's files (not `_test.go` files), so `…/my-util` can be `util` and `…/v8` can be
  `redis`. For a package from outside, the last part of the path serves, without a
  major version such as `v8` or `.v3`.
- **A name that no import has.** A package from outside can be named unlike its path,
  such as `redis` of `…/go-redis/v9`. When `x` of `x.Name()` is no local name, no file of
  the folder declares it for the package, and the file has an import from outside (with a
  `.` in the first part of its path, and no alias), the call is one into that package and
  stays unlinked. In a file with a dot import or a syntax error this is not told, and the
  call is matched as a method call.
- **The target.** A function (no method) of that name in a file of the folder, not in a
  `_test.go` file. A function that is written once for each system is linked in each, see
  [One function for several builds](#one-function-for-several-builds-0880). Other several
  are `AMBIGUOUS`. None, as for a type conversion `pkg.Type(x)`, stays unlinked.
- **Hidden.** A parameter, receiver, named result, variable, constant or type of the
  function with the name of the import hides it, from the end of its declaration to the
  end of its block: in `config := config.Load()` the right side is the package, and
  `config.Get()` after it is a method call. A blank import and a dot import bring no
  name in.

### `name()` and `value.name()`

- A plain call goes to a function of the same folder, or of a dot import of a package of
  the project (exported names). It never reaches a method, and a function of a
  `_test.go` file only from a `_test.go` file. A built-in such as `len` or `close` is
  linked only when the folder has a function of that name. A call of a parameter or a
  local variable is a call of a value and is not linked.
- A method call goes to a method, never to a plain function. It follows the written type
  of `value`, see below.

A call outside every function, such as `var x = cart.New()`, is a use of the file when
it is a plain or a package call, or a method call whose type leads to the method.

### One function for several builds (0880)

Go lets one function be written once for each system, as in `open_unix.go` and
`open_windows.go`. A call that can only mean these is linked to each of them, as
`RESOLVED`: a package call, a plain call, a call through a dot import, and a method call,
by the type or by the name.

- **Which count.** Valid Go has two functions of one qualified name (`Open`,
  `Lock.Hold`) in one package only behind build constraints. So they are those of one
  folder and one `package` line, in different files, all of them `_test.go` files or
  none. The `//go:build` lines and the file name endings are not read. A file whose name
  begins with `_`, such as a disabled `_open_darwin.go`, is built nowhere: what it
  declares counts for its own calls alone.
- **The calling file.** Its own function wins: it is the only one of that build. A call
  from a third file, such as `helper_windows.go`, is linked to each, also to those that
  are not built with it.
- **Another package in the folder.** A generator with `package main` beside `package p`
  is not reached from `p` or from an import of the folder, so it is left out before the
  others are compared. Two generators cannot be told from twins when the folder itself
  is `package main`.
- **What stays `AMBIGUOUS`.** Methods of one name of different types, and functions of
  different folders, also when only some of them are twins.
- **Counts.** The call has one row for each target. The blast radius and its
  `confidenceSummary` count links, so a caller of two changed versions counts once for
  each. `ask "who calls Open"` names the caller once.
- **Routes.** A route names one handler. When the handler is written once for each
  system, it is the one in the file of the route, else the first by path.
- **`watch`.** It does not read an unchanged caller again, so a version that is added
  gets no link and the row of one that is removed stays unresolved until the next
  `ledgerful index`.

### The type of `value` (0877)

A type is a folder and a name. The call goes to the method of that type.

**Where the type is written.** A parameter, receiver, named result or `var x T`; `T{}`,
`&T{}`, `new(T)`, `make(..)`, `x.(T)` and a conversion `T(x)`; a case of a type switch
with one type; a field of a struct; a result of a function or method; an element of a
slice, array, map or channel, also from `range`, and a map key. A variable without a
type, such as `x := store.Open()` or a package variable, has the type of what it is
given. The same is so for a constant; one that repeats the line before it in a
`const (..)`, as after `A Kind = iota`, has the type of that line. A pointer is the type
that it points to.

**Which method.** Go's rule of depth: a method or field of the type itself comes first,
then those of the embedded types, level by level. A field hides a method below it, and
its call is a call of a value, which is not linked. Two methods on one level are
`AMBIGUOUS`. An embedded type from outside on the same level can have the name too, so
there is no link. An interface has its own methods and those of the interfaces that it
embeds. `type A B` has the fields of a struct `B`, or the methods of an interface `B`,
not the other methods of `B`. An alias `type A = B` is `B` (0879): the call goes where a
call on a `B` goes, and an embedded `A` is a field of the name `A`. A method declared on
`A` is one of `B`. Each name of a `var (..)` block is a package variable like a single
`var`.

A call through an interface goes to the method of the interface. Which types implement it
is not followed, so a changed `Repo.Fetch` does not name a caller that has a `Loader`.

**No link.** The type of `value` is from outside the project or built in, or it is a type
of the project that has no such method. What any other function or method from outside
gives counts as outside too.

**The type is not known.** The method is matched by its name, as before, but a method of
an interface is not counted when a method of another type has the name. This is so for:

- a type parameter, also as the target of an alias (`type A[T any] = T`);
- what a type from outside with type arguments gives, such as `p.Load()` of an
  `atomic.Pointer[T]` (the call of `Load` itself is not linked);
- the result of a function from outside that is written with type arguments, or that is of
  `slices`, `maps`, `iter`, `cmp`, `unique`, `weak` or `golang.org/x/exp/slices` or
  `maps`, and of a call of a function value from outside;
- a struct or interface that an alias writes without a name (`type A = struct{..}`), and
  aliases that name each other;
- a type that a function declares, and a struct or interface written without a name;
- a type, function or variable whose two declarations differ, such as behind build tags
  (other imports in the two files make no difference);
- a chain of more than 32 steps.

A change in the file of a type alone takes effect with `ledgerful index`, incremental or
not.

A changed `go.mod` or `package` line takes effect with the next `ledgerful index`.

**Not followed:** `replace` and `go.work`; a `_test` package that calls what an
`export_test.go` declares; a handler of another package
written as `api.Checkout` in a route when several functions have that name (it is taken
by name, as before); after a function is removed or renamed, a file that calls it only
outside every function (its calls inside functions are found).

## Java calls (0870)

Java writes its types, so a Java call follows the type to the method. No Java call is
matched by its name alone.

**A type name** in a file means, in this order: a type parameter or a local class
(never linked); a type nested in a type around the call or in what that type extends or
implements; a type of the same file; a single-type import; a type of the same package; a
type of an import on demand (`import a.b.*;`). An import of something outside the project
ends the search. Two types at one step are `AMBIGUOUS`, such as two files of the project
that declare `com.x.Foo`. `Outer.Inner` and a name written in full work too. A name such
as `String` or `Object` is a type of the project only when a step before the imports on
demand finds it. A private nested type is not inherited. A type nested in a superclass or
interface outside the project is not known, so the search goes on with the next step.

**The calls that are followed:**

- `Type.name()` goes to the method `name` of that type, or of the nearest superclass, or
  of an interface that has it.
- `x.name()` goes to the method of the written type of `x`: a parameter, a local
  variable, a field (`this.x` too, and a field of a superclass of the project), the
  variable of `for (T x : ..)`, `catch`, `try (..)` or `instanceof T x`, a record
  pattern, and `var x = new T()`. The innermost declaration wins, so a variable hides a
  type of the same name.
- `name()`, `this.name()`, `super.name()`, `Outer.this.name()` and
  `Interface.super.name()`. A plain call takes the method of the type around it, then of
  its superclasses and interfaces, then the same for the outer type, then a static
  import. Private methods and fields are not inherited.
- `new X()` goes to the constructor of `X`. A class without a written constructor has
  nothing to link to.

The index keeps one row for all overloads of a name in a type. The number of arguments
chooses between the rows of a type and its supertypes; the types of the arguments are not
read.

A superclass or interface outside the project ends the search for a method that was not
found before it, as the method can come from there. So do the methods of
`java.lang.Object` and of an enum, the accessors of a record that are not written, and a
type with a Lombok annotation that writes members. A few interfaces of the Java library
whose methods are known, such as `Runnable`, `Comparable` and `Serializable`, end the
search only for their own methods.

A call on an interface goes to the method of the interface. A change of an
implementation therefore does not name those callers.

**Not followed:** a call on the result of a call (`a.b().c()`) or on a field of a
variable (`a.b.c()`), a lambda parameter without a type, `var` from anything but `new`,
a variable whose type is a type parameter or an array, a pattern variable outside the
`if`, `while`, `&&` or `case` that binds it, `new Foo().name()` and `((Foo) x).name()`,
`outer.new Inner()`, `this(..)` and `super(..)`, calls inside the body of an anonymous
class or enum constant, calls outside every method, method references, reflection,
generated methods, and Kotlin, Groovy and other sources.

An unlinked call is stored with a name that the file alone gives: `x.name`, `new.{type}`,
`{name}.external` when the file has no method of that name, `{name}.overload` when it has
several. For that name, `new example.Box()` is compared with the type path
after the file package.

`index` and `index --incremental` build the call graph anew, so they see a changed
superclass or import. `watch` does not read the callers again: a call in a file that did
not change keeps its old target, while that exists, until the next index.

## Declarations in C and C++ (0868)

A header declares a function and a source file defines it. Both have a row, and a call
goes to the definition.

- **Declaration.** A function or method without a body: a prototype, an `extern` or a
  forward `static` one, a method declared in its class, `= 0` and `= delete`.
  `= default` and a body inside a class are definitions. A declaration and a definition
  of one function in the same file are one row, a definition, when both are written in
  the same way (`int f();` in `namespace ns` and `int ns::f() {}` are two).
- **Internal linkage.** `static` outside a class, or in an unnamed namespace. Such a
  function of another file is no target, unless that file is a header or the calling file
  includes it as a source file (`#include "impl.c"`).
- **The choice.** A declaration is left out when its own definition is among the
  candidates of the name: one of the same name in the same namespaces and types. After
  `using namespace ns;`, a definition written as `Widget::value` is that of
  `ns::Widget::value`, unless a class `Widget` outside `ns` declares it. A method
  written in its class belongs to that class only. Behind a place that the parser cannot
  read, as uneven braces in an `#if`, the namespace of a function can be lost. When the
  file opened a namespace before that place, the only function written in a namespace
  that fits counts. A declaration without its definition, as of a library outside the
  project, stays. Then one candidate is the target, one in the calling file wins, and
  several are `AMBIGUOUS`. Declarations alone are matched as before.
- **A changed declaration.** `scan --impact` and `change-context` show the callers of
  its definition when there is one.
- **Dead code.** A declaration of a definition that is called is not listed.

- **What a call names.** `Status::Bad()` goes to the `Bad` of `Status` when there is one.
  `ns::Widget::run()` goes to the `Widget` in `ns` before another `Widget`.
  `::close()` goes only to a function outside every namespace and type.
  `std::move()` is never linked. A call on another object, as `list.size()`, is matched
  by the last name, as its type is not known. With several methods of that name it is
  `AMBIGUOUS`, also when one is in the calling file. A method name that the C++ standard library
  has as well is never linked by the name alone.

The overloads of a name in one file have one row, so a call goes to that row and not to
one overload. The same is true of functions of one name in two namespaces of one file.
Overloads that are defined in different files are `AMBIGUOUS`.

Not followed: overloads by parameter types, macros, function pointers, templates,
includes of includes, and which of two platform files is meant.

## Honesty ceiling (quantitative)

Measured on a clean full index of this repo (mostly Rust), the realistic ceiling
for name+path heuristics is roughly **1–2% of structural edges**:

- The **unresolved majority is third-party / stdlib by design** (`unwrap`,
  `join`, `to_string`, `clone`, `expect`, crates.io, npm, PyPI). Binding those
  names would be a regression, not progress.
- The **ambiguous majority is `METHOD_CALL`** and needs **receiver-type
  inference** this engine does not perform (stack-graphs / SCIP territory).
- A method name that is not on the standard list can still bind wrongly: with an
  unknown receiver, `x.route()` of a third-party crate goes to the only local
  method named `route`. The other way round, a local method with a standard name
  (`insert`, `len`) has no link from `x.insert()` unless `x` is `self`.
- **Glob / wildcard imports** bind names this engine cannot enumerate and never
  prove locality.
- **Go method calls** follow only a type that is written (see "Go calls"); where it is
  not known, they are matched by the method's name. Go `replace` and `go.work` are not
  read.

## SCIP augment (0095)

`ledgerful index --auto-scip` (or `--scip <path>`) **augments** the native call graph; it never
replaces it. Ordering:

1. Native full/incremental index builds `project_symbols` and heuristic `structural_edges`.
2. SCIP index is generated (or loaded) and **definitions** are mapped to native symbol ids via
   document path + range containment (0-based SCIP → 1-based native; innermost span wins).
3. SCIP **reference** occurrences become additional `structural_edges` with `evidence = scip:ref`,
   `resolution_status = RESOLVED`, high confidence. Unmapped caller or callee → skip (never guess).

**Precedence (deterministic):** when SCIP and native both have an edge for the same
`(caller_symbol_id, callee_symbol_id)` — **regardless of `call_kind`** — prefer SCIP evidence:
update the existing row's `evidence` to `scip:ref` rather than inserting a duplicate. Native
method edges are often `METHOD_CALL` while SCIP emits `DIRECT`; matching only on call_kind would
duplicate rows and skip the upgrade.

**Call sites (mutually exclusive, §2.2b):** without `--analyze-graph`, SCIP runs once after
`build_call_graph` in the main index path; with `--analyze-graph`, SCIP runs only inside
`run_graph_analysis` after extract-or-skip (and never fed into `infer_services` on the graph
path; never both — avoids double rust-analyzer runs).

**Output:** `cg_*` fields in `index --json` are **native call-graph only**. SCIP deltas are
additive under the top-level `scip` object (`edges_added` / `edges_updated` / status, plus skip
tallies and `references_seen` on Success — see below).

**Caller resolve + skip hygiene (0157 / 0166):** when both `enclosing_range` and occurrence `range`
map to native symbols, they must **agree** or nest-recover. If the two mapped native spans
**strictly nest** (one properly contains the other on the line axis), prefer the **innermost**
id and emit the edge (`edges_recovered_nest_prefer`). Disjoint spans, equal full spans with
different ids, non-nested partial overlap, or a missing span row for either id still yield
`EnclosingDisagreement` (no edge; never invent a caller). High-cardinality skips are **counted**,
not per-occurrence `warn!` spam: look at `scip.edges_skipped_enclosing_disagreement`,
`scip.edges_recovered_nest_prefer`, `scip.edges_skipped_unmapped`,
`scip.edges_skipped_invalid_occ_range`, `scip.definitions_skipped_invalid_range`, and
`scip.references_seen` on `index --json` (and non-zero lines in the human SCIP section). Rate
**remaining** disagreement quality as
`edges_skipped_enclosing_disagreement / references_seen` (recovery is counted separately and
does not inflate disagreement). One summary WARN fires only when disagreement and/or invalid-range
counts are non-zero (not for unmapped-only / re-run duplicates / nest recovery alone). First ≤3
disagreement samples (path + enc/occ ids) are at `debug!` (`RUST_LOG=debug`).

**Honesty note (common on Rust + rust-analyzer):** enclosing spans often include leading trivia
(doc comments / attributes) while native tree-sitter spans start at the item, so enc/occ map to
ancestor vs function. **0166 nest-prefer** recovers those nested cases via native span geometry;
disjoint or ambiguous non-nested geometry remains a conservative skip. This is not stack-graph
completeness and does not drop the disagreement fence for non-nested cases.

**What SCIP does not do here:** write `project_symbols` (that path was removed — external symbols,
off-by-one lines, and last-occurrence ranges are gone with it); flip on by default; cover every
language in one run (detection still picks one toolchain for generation by Rust → TS → Python
priority; **scip-clang / scip-go are not auto-wired**); receiver-type inference for the ambiguous
`METHOD_CALL` majority on machines without an indexer; claim stack-graph completeness; consume
scip 0.9 typed ranges (classic empty ranges may yield one process-level WARN).

**Honesty:** SCIP statuses in `index --json` (`scip.status`, snake_case):

| Status | Meaning |
|--------|---------|
| `did_not_run` | Neither `--auto-scip` nor `--scip` was requested |
| `unavailable` | Capability probe found **no** capable indexer (honest, non-alarming; not a hard failure) |
| `failed` | Generation or ingest failed (native index continues) |
| `success` | Edges were (re)applied (may still be zero edges) |
| `skipped_stale` | Legacy constructor only; production paths always re-apply |

"SCIP did not run" is distinct from "no indexer available" (`unavailable`) and from
"SCIP ran and added zero edges" (`success` with `edges_added = 0`). SCIP only adds edges
where the native-span resolver hits; stdlib/external symbols must not appear as project
`scip:ref` callees. Requested augment **always re-applies** edges (idempotent); hash is audit-only.

**scip-clang:** not wired into `--auto-scip` (no Windows binary on official releases; needs
`compile_commands.json`). Manual path: run scip-clang externally →
`ledgerful index --scip path/to/index.scip`. Doctor reports `scip-clang-not-wired` (info)
when C/C++ **product** sources are present (not test fixtures or `vendor/`).

A prior native index is **no longer required** for `--auto-scip`: native indexing always runs first.

## Structural blast radius (0106)

`ledgerful impact` and `ledgerful scan --impact` enrich the ImpactPacket with
additive **`blastRadius`** (call-graph punchlist). This is **not** deploy
`highBlastResources`.

| Rule | Behavior |
|------|----------|
| Default depth | **1** (direct reverse callers of changed symbols) |
| `--blast-depth 2` | Hop 2 only from nodes reached via high-confidence discovery edges, along high-confidence expansion edges |
| High confidence | Product class `SCIP_BOUND` or `RESOLVED` (`evidence` starts with `scip:` **or** status `RESOLVED`) |
| Never expand | AMBIGUOUS / UNRESOLVED / CAPPED (AMBIGUOUS may appear on hop-1 punchlist with labels) |
| Seed join | `file_path` + `symbol_name` and/or `qualified_name` — **never** bare name alone |
| Caps | Fan-out 50/hop, total 200 (config); CLI max depth 2; config ceiling 3 |
| Query path | No SCIP generate / full reindex |

**Which callers come first.** A changed file also holds functions that were not
edited. When the run compared the file with its previous version, the calls to
edited, added or uncompared symbols come first at hop 1, then the calls to
unchanged symbols. Inside each group, callers in files outside the change come
before callers in the changed files, and the order is by caller path and name. The caps cut from the end, so a caller of an
unchanged symbol is dropped before a caller of an edited one, and is still listed
when there is room. At hop 2 and beyond, callers reached through an edited symbol
come first. Without a comparison (`--paths`, no previous version) all callers are
one group, again with callers outside the change first. An edit
outside every symbol, such as a `use` line, does not mark the symbols of its file
as edited.

When a cap cuts hop 1, the first honesty note about it ends with
`; N of M callers of edited or uncompared symbols shown` (M counts callers, not
edges). `change-context` also lists the files with such a hop-1 call first in
`agentSummary.mustTouchSample` and in the `blast` entries of `readSet`. Inside
each group, files whose strongest link is sure (`SCIP_BOUND` or `RESOLVED`) come before the
others, then lower hops, then the order is by path. A `blast` entry with a
known link says why in `readSet[].why` (see `docs/agent-output-contract.md`).
`mustTouchFiles`, `mustTouchSymbols` and `edges` stay sorted as before.

**Calls of removed functions.** When a changed file lost a function or method
(both versions read without syntax errors, for TypeScript and JSX also in the
second reading that `docs/Features.md` describes), or was deleted, the calls that still
name it are hop-1 edges and count as callers of edited symbols. Such an edge is
never `RESOLVED`: a call that an older index had bound shows `UNRESOLVED`, and
every one has `evidence` starting with `target_removed:`.

When another changed file gained a function of the same kind and name, it may have
moved there. Then only a call whose path or import still names the old file is
listed this way. Calls that the index has bound, to the old place before the edit
or through an import after it, are listed as ordinary callers of the new one.

An index from before the edit still has the row of the function and the calls it
could bind to it; only those are listed. A newer one has only the name as
written, so a call is listed only when:

- its path or import names the file of a removed function (Rust `use` and paths,
  relative TypeScript imports and `require`, Python `import` and `from` imports, Go
  `package.Name` where the package is named after the folder), or names the type
  of a removed method that no other symbol has; or
- it is a bare or method call, no other symbol of the project has the name, and
  the name is not a known standard library method. A plain Rust, Python,
  TypeScript or JavaScript call must also be in the same file or in a file with a
  star import. A Rust method chain that starts at another type, as in
  `Other::new().name()`, or at a path of another crate is not matched.

A caller in a changed file is left out when it is gone or its text no longer
has the name (or its import alias) and, for a method call written with its
type, the type. A name that only a comment still has keeps it listed. The
calls of a function (not a method) are left out when its file, as it is now,
still has the name from somewhere the caller can see: it imports it, declares
a value or type of that name at its top level, or passes on names of another
file (`pub use ..::*`, `export .. from`, a Python star import; a star is not
checked for the name). In Rust a private `use`, `const`, `static` or `struct`
counts only for callers in that file and its submodules, and others need
`pub` or `pub(..)`, whose scope is not checked. In TypeScript and JavaScript another file needs an `export`. A bound
Rust method call is left out when its chain starts at an outside crate other
than the standard library.

When several removed methods have one name, such as a trait method and its
implementations, a call that only the name tells counts for one of them. With
an index from before the edit such a call, which it could not bind to one of
them, is not listed.

So some are left out: Rust `self.name(..)` when another type has the name, a type
imported under another name, TypeScript path aliases and default imports, calls
through a re-export or a value, a removed overload or `cfg` twin whose name is
still there, a caller that was renamed or moved while the index is from before
the edit, and calls outside any function.

`structural_couplings` is **derived** from blast hop-1: only calls whose callee was
edited, added or removed, or could not be compared (0768). Depth-1 + confidence
filters are a portable floor, not a complete or compiler-proven call graph.
Read `blastRadius.mustTouchFiles` / edges before edits; use `--json` for the
full edge list.

## Edge confidence product (0117)

Blast edges carry always-present **`confidenceClass`** plus a blast-level
**`confidenceSummary`** (class counts). Change-context exposes the **same
counts** under `blast.confidenceSummary` (no edge dump — deliberate token
budget). Schema versions stay ImpactPacket `"v1"` / change-context `1`.

## Affected HTTP flows (0118)

`impact` / `change-context` / `scan --pr` expose **`affectedFlows`**: registered
HTTP routes (`api_routes`) touched by the change set (handler symbol, handler
impl file, registration file, and optionally blast **`edges`** — never bare
`must_touch_*` name sets). `endpoints --changed` uses the **same match library**
with an **uncapped** key set (report payloads still cap sample `flows` at 20).

A route is method, path with its mount prefix (0882), framework and
registration file (0858), for both
`endpoints` and `affectedFlows`: `GET /health` of two services is two routes. A
script compiled from a TypeScript file is listed under that file when both
register the route, their names differ only in the extension, and the script is
beside the source or in a `dist`, `build`, `out` or `lib` folder of the same
project. In a build folder, the folders behind it are those of the source
without at most one root folder such as `src`, so `dist/worker/index.js` is not
`api/src/index.ts`.

A TypeScript or JavaScript handler written in place has no symbol. It is matched
(`inline_handler`, 0857) when its text calls a name that the registration file
gives to an edited function, or to a function that reaches one within the blast
depth: a use outside functions (`file_uses`) or a call edge that starts in that
file. Strings, comments, longer names and methods of other objects do not match.
The index keeps one name for each file and function, so a file that calls the
same function as `greet()` and `hi()` is matched by one of the two. Constructors
(`new N()`) and tags (`<N />`) do not count.

| In scope | Out of scope |
|----------|--------------|
| Indexed route method + path + handler + framework | CRG-style multi-hop **execution-path** / call-chain flows |
| Optional `confidenceClass` only on blast-mediated hits (0117) | Distributed traces / OpenTelemetry |
| Honest statuses when map missing/empty/CI index-free | “All languages” / guaranteed path claims |

**Route map ≠ CRG path-trace.** Ledgerful productizes route registrations already
indexed; CRG `get_affected_flows` builds call-chain flows from entry points.
Do not treat `affectedFlows` as a complete user journey or stack-graph proof.
`available` + `flowCount` 0 = no registered routes touched (all-clear).

### Supported frameworks (route extractors)

Indexed HTTP registrations (tree-sitter extractors) — not “all frameworks”:

| Language | Frameworks |
|----------|------------|
| **Rust** | Axum, Actix, Rocket |
| **Go** | Gin, `net/http` |
| **TypeScript / JS** | Express, Fastify |
| **Python** | FastAPI, Flask |

Other stacks are out of the map until extractors exist. Empty `api_routes` →
`empty_map` / “no endpoints indexed”, not a silent all-clear on unknown frameworks.

### Go positioning (honest)

Ledgerful **does** ship Gin / `net/http` route extractors and Go call extractors.
A call of `package.Function()` is followed to its package, and a method call to the
written type of its receiver (see "Go calls").
That is **not** a claim of CRG-parity path tracing. Peer CRG FAQ material documents
weaker Go flow detection (order-of-magnitude **~33% recall** on some Go fixtures)
versus stronger TypeScript/Python paths. Ledgerful `affectedFlows` is still a
**registration map** over indexed routes, not an execution-path tracer — treat Go
coverage as best-effort route detection, not marketing completeness.

### Product classes

Class is a pure function of `resolution_status` + `evidence` (scip prefix first):

| `confidenceClass` | Predicate | Discount guidance |
|-------------------|-----------|-------------------|
| **`SCIP_BOUND`** | `evidence` starts with `scip:` | Highest available precision path; still not stack-graph completeness |
| **`RESOLVED`** | status `RESOLVED` and not SCIP | Unique local candidate **heuristic** — floor, not certainty |
| **`AMBIGUOUS`** | status `AMBIGUOUS` | Never expand; **blast count 0 on production index** (see ceiling) |
| **`UNRESOLVED`** | status `UNRESOLVED` | Null-callee by construction; not on blast hop-1 |
| **`CAPPED`** | status `CAPPED` | Resolution budget; do not expand |
| **`UNKNOWN`** | anything else | Fail-soft; never promote to SCIP_BOUND / RESOLVED |

`is_high_confidence` ≡ class is `SCIP_BOUND` or `RESOLVED`. Pair-collapse
priority is class-derived (SCIP_BOUND > RESOLVED > AMBIGUOUS > UNRESOLVED >
CAPPED/UNKNOWN) and bit-identical to the pre-0117 collapse order.

Primary **production** blast split is **SCIP_BOUND vs RESOLVED** (bound reverse
callers). Float `confidence` remains call-kind defaults — prefer class counts
over treating 1.0 as compiler proof.

### Bound-callee blast ceiling

Hop-1 blast joins only rows with **non-null `callee_symbol_id`**. In the index
pipeline, `AMBIGUOUS` and `UNRESOLVED` always write null callees, so they do
**not** appear on real blast punchlists. They remain real index statuses (and
full classifier classes for fixtures / future surfaces). Agents should **not**
expect AMBIGUOUS to be a common blast tier today.

Honesty: blast lists **bound reverse-callers only**; ambiguous/unresolved call
sites stay in `structural_edges` with null callee and do not expand must-touch.

### Cross-tool mapping (CRG + Graphify)

Peers often tag edges EXTRACTED / INFERRED / AMBIGUOUS. That is an emerging
**cross-tool convention**, not a Ledgerful rename target.

| Peer tier | Closest Ledgerful idea | Caveat |
|-----------|------------------------|--------|
| EXTRACTED | Call-site existence (all tree-sitter edges) — **not** RESOLVED | Do not advertise RESOLVED as EXTRACTED |
| INFERRED | RESOLVED (heuristic bind) / non-SCIP; Graphify may mean **LLM** links | Different mechanisms (CRG is AST/heuristic) |
| AMBIGUOUS | AMBIGUOUS | Same discount posture; not on production blast punchlist |
| (no peer) | SCIP_BOUND | Ledgerful SCIP augment path |

### Agent metadata: CRG `context_savings` vs Ledgerful change-set signals

CRG MCP tools may ship **`context_savings`** (token estimates for retrieved
context). Ledgerful ships **different** agent-facing signals — do not equate them:

| Signal | Tool / field | What it means |
|--------|--------------|---------------|
| CRG `context_savings` | CRG MCP | Token-budget / savings estimate for assembled context |
| Ledgerful `affectedFlows` | impact / change-context / PR | Registered HTTP routes touched by the change set |
| Ledgerful `testCoverage` / `testGaps` | impact / change-context / PR | Structural coverage gaps from `test_mapping` and from the test files whose test the index cannot name, `FILE_USE` (not line coverage) |
| Ledgerful blast counts / `confidenceSummary` | impact blast + change-context `blast` | Bound reverse-caller class counts (not full edge dump on change-context) |

CRG `get_impact_radius` may return full edges; Ledgerful **change-context is
counts-only by design** (token budget). Full edges:
`ledgerful impact --json` / `scan --impact --json`.

### Ban list (claim hygiene)

- Do **not** claim RESOLVED ≡ EXTRACTED or compiler-complete call graphs.
- Do **not** claim “100% call graph” or completeness KPIs from RESOLVED%.
- Do **not** market AMBIGUOUS as a common blast punchlist tier.
- Do **not** dump full edges into change-context (0114 fence).

## What this cannot do

The following remain out of reach of a name+path heuristic:

- Re-exports (`pub use`) are followed only for plain calls, not for names of
  several parts (see the imported-type lookup above)
- Glob imports (`use foo::*`, `from x import *`) — recorded non-enumerable; never prove locality
- Conditional compilation (`#[cfg(...)]`)
- Macro-generated symbols
- Dynamic / reflective dispatch
- Trait / interface dispatch that needs type inference on the receiver
- The class of a receiver beyond [its construction](#a-method-called-on-a-variable-0845),
  [a class that Python code names](#a-method-called-on-a-class-in-python-0850),
  [the written type of a field or name](#a-method-called-on-a-field-or-a-typed-name-0847),
  [of the fields behind it in TypeScript](#a-method-called-on-what-a-field-holds-in-typescript-0912),
  [a Python class behind its module](#a-class-behind-its-module-in-python-0904)
  and [the return type of a Python function](#a-method-called-on-what-a-function-returns-in-python-0903):
  no inferred types
- Multi-package root mapping for names of several parts (Cargo workspace
  members), nested `go.mod`, `tsconfig` paths / legacy `baseUrl` — 0092 Part 2,
  declined without a fixture

## External stays external

Third-party and stdlib calls must stay `UNRESOLVED`. Conflating “external” with
“we did not try” is an honesty failure. Python/TypeScript member calls are stored
as dotted `receiver.field` (same shape Go uses for import-package selectors). The
resolver refuses bare-segment fallthrough on multi-segment names (a
[variable that holds an object](#a-method-called-on-a-variable-0845) names its class, which is
no fallthrough), so neither a
unique local function nor a same-file Method named `loads` can absorb
`json.loads`. The same rule applies to Rust `use std::fs` + `fs::write` even
when a local `mod fs` exists elsewhere in the crate.

Java calls have their own rules, in [Java calls](#java-calls-0870).

## Downstream impact

`AMBIGUOUS` and `UNRESOLVED` edges write `callee_symbol_id = NULL`. Centrality,
dead-code evidence, and structural coupling only consume non-null callees. Making
resolution more precise therefore **moves** those outputs (more or fewer edges
with a concrete callee). That is intentional and is called out in `CHANGELOG.md`.
The dead-code scorer also reads the names of unlinked method calls and of the
`Self::` and `<T as Trait>::` calls named in step 4: a Rust
method (`Type.name`) or a trait-impl method without a known caller has unknown
reachability when such a call has its name, and so has each callable that such a
method calls, directly or not. It does not treat those rows as
resolved callees.

Some code can run without a link to it (0753). The scorer also counts these,
and what they call, as unknown: each implementation of a method of a trait that
the project declares, when the declaration in the trait is called or is an entry
point (matched by the names of trait and method); each `Drop::drop`, which the
compiler calls; each free Rust function that an unlinked plain Rust call names;
and, for an `AMBIGUOUS` plain call from or to C or C++, each function of the
called name on the other side. A Rust function that `wasm_bindgen`, `napi`,
`pyfunction`, `pymodule`, `uniffi::export` or `no_mangle` exports is public API,
because its callers in other languages are not linked. Methods exported through
an attribute of their `impl` block are not recognised. [Python](#unused-code-in-python-0909)
and scripts have their own cases. `dead-code --prune`
offers only symbols that are proven unreachable.
