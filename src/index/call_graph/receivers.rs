//! Which module the name in front of `lib.work` is where the call stands
//! (0803), by the scopes of the file.
//!
//! A name that anything else than an import binds there, such as a parameter, a
//! local, a class or a later assignment, is no module.

use super::types::{
    CallEdge, CallKind, EXPRESSION_EVIDENCE, ITSELF_EVIDENCE, InitMark, LOADED_CALL, OWN_EVIDENCE,
    ThisMark, VALUE_EVIDENCE, constructed, init_mark, made_mark, order_mark, this_mark,
};
use crate::index::call_facts::{
    loaded, pattern_names, string_of, taken_property, unwrapped, written_members,
};
use crate::index::languages::python::{
    SelfClasses, capture_names, parameter_names, read_self_classes, target_names,
};
use crate::index::languages::typescript::{ScriptClasses, select_ts_language};
use crate::index::module_exports::{GIVEN_MEMBER, suppresses};
use crate::index::resolve::{
    Called, Family, Hidden, Made, ModuleRef, OfField, Returned, file_family,
};
use std::cell::{Cell, OnceCell};
use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::path::Path;
use tree_sitter::{Language, Node, Parser};

mod fields;

pub(crate) use fields::{object_type_of, python_type, script_type_of};

/// So many return types are followed behind one object (0903). It also ends
/// `x = x.next()`, where the call is asked of the binding itself.
const MAX_STEPS: usize = 5;

/// A name that is bound in more ways than this is not followed (0905).
const MAX_BINDINGS: usize = 8;

/// So many bindings of names with several of them are asked for one call. Each
/// asks two more questions a step, so a row of such names grows fast (0905).
const MAX_ASKS: usize = 64;

/// What a binding gives its name.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Imported {
    of: ModuleRef,
    /// `import a.b` of Python, which also makes `a.b` reachable.
    plain: bool,
}

/// What the value of a declaration of a script can be (0818).
#[derive(Debug, Default, Clone)]
struct Given<'c> {
    /// A class or function of the file.
    own: bool,
    /// Something that a module gives, in a form that is not followed.
    loaded: bool,
    /// The names that it is taken from, as `lib` of `lib.Kit`.
    from: Vec<&'c str>,
}

#[derive(Debug)]
enum To<'c> {
    /// `until` is where the code ends that surely has it: the end of its
    /// branch, `usize::MAX` for a statement that always runs.
    Module(Imported, usize),
    Other,
    /// A value of a script about which more is known.
    Value(Given<'c>),
    /// `name = None`, the place of a module that is missing. `always` when
    /// the statement is in no branch.
    Cleared {
        always: bool,
    },
}

/// What a binding leaves of the name, see [`To`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Left {
    /// `which` of [`Name::modules`].
    Module {
        until: usize,
        which: usize,
    },
    Other,
    Nothing,
}

/// What says the class of a variable (0847).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Source {
    /// A construction.
    Made,
    /// The written type of a variable.
    Typed,
    /// The written type of a parameter.
    Parameter,
    /// A call of no plain name: its return type says it (0903), or the class
    /// behind the module of `lib.Kit()` (0904).
    Returned,
    /// `const l = ctx.location` of a script (0912): what the fields hold of the
    /// object of the name `class`, or of `this` of the class that is declared at
    /// this byte.
    Member(Option<usize>),
}

/// The names of fields behind one another, `nested.location` (0912). No more
/// than [`MAX_STEPS`].
#[derive(Debug, Clone, Copy, Default)]
struct Chain<'c> {
    names: [&'c str; MAX_STEPS],
    len: usize,
}

impl<'c> Chain<'c> {
    fn names(&self) -> &[&'c str] {
        &self.names[..self.len]
    }

    /// `None` when there are too many.
    fn then(mut self, names: &[&'c str]) -> Option<Self> {
        let end = self.len + names.len();
        self.names.get_mut(self.len..end)?.copy_from_slice(names);
        self.len = end;
        Some(self)
    }
}

/// Whose fields a path of a script starts with.
#[derive(Debug, Clone, Copy)]
enum Root<'c> {
    /// The object of the name.
    Name(&'c str),
    /// `this` of the class that is declared at the byte.
    Own(usize),
}

/// A call of Python whose value a variable is given (0903), or that is the
/// object of another call (0908).
#[derive(Debug, Clone, Copy)]
struct Call<'c> {
    /// `make`, `lib.make`, `self.db.open` or `Kit().create`: the text of what
    /// is called.
    callee: &'c str,
    /// Where the call starts and ends.
    span: (usize, usize),
    awaited: bool,
}

/// `name = Class(..)` of Python or `name = new Class(..)` of a script (0845),
/// or a name with a written type (0847).
#[derive(Debug, Clone, Copy)]
struct Construction<'c> {
    class: &'c str,
    /// Where the binding stands.
    at: usize,
    /// Where the object is made, or the type written.
    made_at: usize,
    /// Only code from here on has it: the body of the function of a parameter.
    after: usize,
    source: Source,
    /// The written type and where, for `name: Kit = make()` of Python, whose
    /// call can be that of a function.
    or_type: Option<(&'c str, usize)>,
    /// The call that is the value, whose return type is asked last.
    call: Option<Call<'c>>,
    /// The name holds what these fields of the object of the type, or of the
    /// object that [`Source::Member`] says, hold (0912).
    path: Chain<'c>,
}

/// What a file says of the objects that it makes (0845).
#[derive(Default)]
struct Objects<'c> {
    /// By scope and variable, all that say a class, in their order (0905).
    variables: HashMap<(usize, &'c str), Vec<Construction<'c>>>,
    /// `x().name(..)` of Python, by where the outer call starts and ends: the
    /// call that is the object, such as `Class(..)`. A row of calls is followed
    /// through these (0908).
    calls: HashMap<(usize, usize), Call<'c>>,
    /// `object.name = ..` anywhere in the file.
    patched: HashSet<(&'c str, &'c str)>,
    /// What a script gives an object, `kit.go = ..` and `Object.assign(all.kit, ..)`,
    /// and Python by `setattr(kit, "go", ..)`: the object as written and the
    /// member, `None` for any (0911).
    members_given: HashSet<(&'c str, Option<&'c str>)>,
    /// A script's `Object.prototype.name = ..`.
    prototyped: HashSet<(&'c str, &'c str)>,
    /// Python's names under `global`, `nonlocal` or `del`, and a script's
    /// `(name as T) = ..`: no variable of theirs is followed.
    dropped: HashSet<&'c str>,
    /// What says the class of a field, by where the class starts (0847).
    fields: HashMap<(usize, &'c str), fields::Field<'c>>,
    /// The classes of Python, by where they start.
    classes: HashMap<usize, fields::ClassBody<'c>>,
    /// `self.field.method = ..` and `this.field.method = ..`.
    replaced: HashSet<(&'c str, &'c str)>,
    /// The object of a call of a script that the callee does not keep, by where
    /// the call starts and ends.
    receivers: HashMap<(usize, usize), fields::Receiver<'c>>,
    types: fields::TypeNames<'c>,
    /// The spans of `calls` that are `new X()` of a script (0907).
    constructions: HashSet<(usize, usize)>,
    /// The names of the classes of a script, by where they start (0907).
    script_names: HashMap<usize, &'c str>,
    /// The written type of a script variable that is given a construction, by
    /// its scope and declaration (0907).
    written: HashMap<(usize, usize), (&'c str, usize)>,
    /// The same of a field, `a.field.method = ..` and `Object.assign(a.field, ..)`,
    /// by the last name of the object (0912).
    deep: HashSet<(&'c str, Option<&'c str>)>,
}

impl<'c> Objects<'c> {
    /// Whether the file gives the object `path`, or a part of it, the member
    /// `method` in one of the ways of `members_given` (0911).
    fn gives(&self, path: &str, method: &str) -> bool {
        let mut asked = Some((path, method));
        while let Some((object, member)) = asked {
            if self.members_given.contains(&(object, Some(member)))
                || self.members_given.contains(&(object, None))
            {
                return true;
            }
            asked = object.rsplit_once('.');
        }
        false
    }

    /// Note that a binding of `name` in `scope` says a class. A second word of
    /// the same binding replaces the first.
    fn keep(&mut self, scope: usize, name: &'c str, made: Construction<'c>) {
        let all = self.variables.entry((scope, name)).or_default();
        match all.last_mut().filter(|old| old.at == made.at) {
            Some(old) => *old = made,
            None => all.push(made),
        }
    }

    /// What the binding of `name` at `at` says so far.
    fn kept(&mut self, scope: usize, name: &'c str, at: usize) -> Option<&mut Construction<'c>> {
        let all = self.variables.get_mut(&(scope, name))?;
        all.last_mut().filter(|made| made.at == at)
    }
}

/// What one scope says of a name.
#[derive(Default)]
struct Name {
    modules: Vec<Imported>,
    /// Where it is bound, and what that leaves.
    places: Vec<(usize, Left)>,
    /// The imports in a function with `global` for it: where, and which of
    /// `modules`, the first place of each. It has run or not from there on.
    lifted: Vec<(usize, usize)>,
    /// Where such a function first binds it to something else.
    lifted_other: Option<usize>,
    other: bool,
    /// Bound to a class or function of the file, see [`Given`].
    own: bool,
    /// Bound to what a module gives, followed or not.
    loaded: bool,
}

impl Name {
    /// The modules that the name can be for the code at `at`, which runs from
    /// top to bottom. None when some branch before gives it something else.
    fn modules_at(&self, at: usize) -> Vec<&Imported> {
        if self.lifted_other.is_some_and(|other| other < at) {
            return Vec::new();
        }
        let before = self.places.partition_point(|place| place.0 < at);
        let mut modules = Vec::new();
        for (_, left) in self.places[..before].iter().rev() {
            match *left {
                Left::Module { until, which } => {
                    modules.push(which);
                    // An import that surely ran takes the name from the others.
                    if until == usize::MAX || at < until {
                        break;
                    }
                }
                Left::Other => return Vec::new(),
                Left::Nothing if modules.is_empty() => break,
                Left::Nothing => {}
            }
        }
        let lifted = self.lifted.iter().filter(|(place, _)| *place < at);
        modules.extend(lifted.map(|(_, which)| *which));
        self.each(modules)
    }

    /// The modules of `which`, each of them once.
    fn each(&self, mut which: Vec<usize>) -> Vec<&Imported> {
        which.sort_unstable();
        which.dedup();
        which
            .into_iter()
            .map(|which| &self.modules[which])
            .collect()
    }

    /// The modules that it can be when all of its scope has run.
    fn modules_after(&self) -> Vec<&Imported> {
        let sure = |place: &&(usize, Left)| matches!(place.1, Left::Module { until, .. } if until == usize::MAX);
        let from = self.places.iter().rfind(sure).map_or(0, |place| place.0);
        let after = self.places.iter().filter(|place| place.0 >= from);
        let which = after
            .filter_map(|(_, left)| match *left {
                Left::Module { which, .. } => Some(which),
                _ => None,
            })
            .chain(self.lifted.iter().map(|(_, which)| *which));
        self.each(which.collect())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Module,
    Function,
    Class,
    /// A comprehension of Python or a block of a script.
    Block,
}

struct Scope<'c> {
    start: usize,
    end: usize,
    /// Where the body of a function of Python starts. What stands before it, such
    /// as a default value, runs where the function is written (0845).
    body: usize,
    parent: Option<usize>,
    kind: Kind,
    names: HashMap<&'c str, Name>,
    /// Python's `global` and `nonlocal`.
    globals: HashSet<&'c str>,
    nonlocals: HashSet<&'c str>,
    /// `a` and `a.b` of `import a.b`.
    dotted: HashSet<&'c str>,
    /// The first parameter of a method of Python (0847).
    method: Option<fields::Method<'c>>,
}

impl Scope<'_> {
    /// Whether the code at `at` runs when a function is called, and not where the
    /// function is written.
    fn runs_later(&self, at: usize) -> bool {
        self.kind == Kind::Function && at >= self.body
    }
}

/// A binding as it is found: the scope, the name, what and where.
struct Found<'c> {
    scope: usize,
    name: &'c str,
    to: To<'c>,
    at: usize,
}

struct Scopes<'c> {
    scopes: Vec<Scope<'c>>,
    /// The scopes by start, an outer one first.
    order: Vec<usize>,
    /// Names that a script assigns to somewhere.
    reassigned: HashSet<&'c str>,
    /// The classes and functions that some scope of a script declares.
    own: HashSet<&'c str>,
    /// Those that a script declares more than once.
    twice: HashSet<&'c str>,
    objects: Objects<'c>,
    python: bool,
}

/// The receivers of one file, read when first asked.
pub(crate) struct Receivers<'c> {
    path: &'c str,
    content: &'c str,
    /// Whether the file can import something.
    imports: OnceCell<bool>,
    read: OnceCell<Option<Scopes<'c>>>,
    /// Whether a script has a `new` at all.
    constructs: OnceCell<bool>,
    /// The classes of the file with their methods, for those above one (0845).
    python_classes: OnceCell<Option<SelfClasses<'c>>>,
    script_classes: OnceCell<Option<ScriptClasses<'c>>>,
    /// What is left of [`MAX_ASKS`] for the call that is asked, `None` when it
    /// did not do.
    asks: Cell<Option<usize>>,
}

impl<'c> Receivers<'c> {
    pub(crate) fn new(path: &'c str, content: &'c str) -> Self {
        Self {
            path,
            content,
            imports: OnceCell::new(),
            read: OnceCell::new(),
            constructs: OnceCell::new(),
            python_classes: OnceCell::new(),
            script_classes: OnceCell::new(),
            asks: Cell::new(Some(MAX_ASKS)),
        }
    }

    /// The method that `call` calls on an object of a class that the code
    /// surely names: `kit.run()` after `kit = Kit()` or `const kit = new
    /// Kit()`, and Python's `Kit().run()` (0845), also `self.db.run()`,
    /// `this.repo.run()` and a typed parameter (0847), and Python's `Kit.run()`
    /// on the class itself (0850). The class is looked up where the object is
    /// made, the type written or the class named. `has_method` says whether
    /// the project has a method of the name; else the file is not read for
    /// this.
    pub(crate) fn made(
        &self,
        call: &CallEdge,
        has_method: impl FnOnce(&str) -> bool,
    ) -> Option<Made> {
        let text = call.evidence.strip_prefix("method_call:")?;
        // The text of the call ends before a mark of `self.name()` (0906) or of
        // a call on an expression (0908).
        let text = order_mark(text).map_or(text, |(text, _)| text);
        let text = text.strip_suffix(EXPRESSION_EVIDENCE).unwrap_or(text);
        if this_mark(&call.evidence).is_some()
            || init_mark(&call.evidence).is_some()
            || constructed(&call.evidence).is_some()
        {
            return None;
        }
        let at = call.at?;
        let python = match file_family(self.path)? {
            Family::Python => true,
            Family::Script => false,
            _ => return None,
        };
        let callee = call.callee_name.as_str();
        let bare = !callee.contains('.');
        let method = callee.rsplit_once('.').map_or(callee, |(_, method)| method);
        let variable = callee
            .split_once('.')
            .filter(|(_, rest)| !rest.contains('.'))
            .map(|(variable, _)| variable);
        let self_field = callee
            .strip_prefix("self.")
            .filter(|_| python)
            .and_then(|rest| rest.split_once('.'))
            .filter(|(_, rest)| !rest.contains('.'))
            .map(|(field, _)| field);
        // `this.repo.run()`, `client!.run()` and `this.repo?.run()`.
        let kept_elsewhere = !python && ["this.", "!.", "?."].iter().any(|of| text.contains(of));
        // Python keeps `Kit().run()` as `run`, and every dotted name can be a
        // call on a class (0850).
        // `make().run()` of a script (0907).
        let on_expression = call.evidence.ends_with(EXPRESSION_EVIDENCE);
        // `ctx.location.run()` of TypeScript (0912).
        let behind_fields = self.typed_script() && callee.matches('.').count() >= 2;
        let may = variable.is_some()
            || self_field.is_some()
            || kept_elsewhere
            || python
            || on_expression
            || behind_fields;
        // The grammar does not read a line break after `new`. Looked for once, as
        // a long file has many calls.
        let constructs = || {
            *self
                .constructs
                .get_or_init(|| self.content.contains("new ") || self.content.contains("new\t"))
        };
        if !may || !has_method(method) || (!python && !self.typed_script() && !constructs()) {
            return None;
        }
        let scopes = self
            .read
            .get_or_init(|| read(self.path, self.content))
            .as_ref()?;
        let span = (at, at + text.len());
        let receiver = scopes.objects.receivers.get(&span).copied();
        self.asks.set(Some(MAX_ASKS));
        let made = match receiver {
            Some(fields::Receiver::Field { class, name }) => {
                self.on_field(scopes, class, name, method)
            }
            Some(fields::Receiver::Name(name)) => self.on_variable(scopes, name, at, method),
            Some(fields::Receiver::Path { root, path }) => {
                self.on_path(scopes, root, path, at, method)
            }
            // `this.name()` has rules of its own (0816).
            Some(fields::Receiver::Own(_)) => None,
            None => match (self_field, variable) {
                (Some(field), _) => self.on_self_field(scopes, at, field, method),
                // A name that surely holds an object is not taken for a class.
                (None, Some(variable)) if !python || scopes.variables(variable, at).is_some() => {
                    self.on_variable(scopes, variable, at, method)
                }
                (None, None) if bare => {
                    let &object = scopes.objects.calls.get(&span)?;
                    self.on_object(scopes, object, method, 0)
                }
                (None, _) if python => self.on_class(scopes, callee, at, method),
                (None, _) => None,
            },
        };
        // Where not all was asked, what is left is no answer.
        made.filter(|_| self.asks.get().is_some())
    }

    /// Whether the file is TypeScript, which checks what is written.
    fn typed_script(&self) -> bool {
        [".ts", ".tsx", ".mts", ".cts"]
            .iter()
            .any(|end| self.path.ends_with(end))
    }

    /// The call of `method` on the object that the variable `name` holds at `at`.
    fn on_variable(
        &self,
        scopes: &Scopes<'c>,
        name: &str,
        at: usize,
        method: &str,
    ) -> Option<Made> {
        self.on_held(scopes, name, at, method, 0)
    }

    /// The same behind `steps` return types. Every binding of a name that has
    /// several has to say a class with the method (0905).
    fn on_held(
        &self,
        scopes: &Scopes<'c>,
        name: &str,
        at: usize,
        method: &str,
        steps: usize,
    ) -> Option<Made> {
        let (_, held) = scopes.variables(name, at)?;
        if scopes.objects.patched.contains(&(name, method)) {
            return None;
        }
        if let [one] = held {
            // `Object.assign(location, ..)` of what a field holds (0912).
            let of_field = matches!(one.source, Source::Member(_)) || one.path.len > 0;
            if of_field && scopes.objects.gives(name, method) {
                return None;
            }
            return self.on_binding(scopes, *one, method, steps);
        }
        let left = self.asks.get();
        self.asks
            .set(left.and_then(|left| left.checked_sub(held.len())));
        self.asks.get()?;
        let all = held
            .iter()
            .map(|one| self.on_binding(scopes, *one, method, steps))
            .collect::<Option<Vec<_>>>()?;
        Some(Made {
            method: method.to_string(),
            own: None,
            above: None,
            from: Vec::new(),
            within: None,
            on_class: false,
            only: false,
            typed: false,
            otherwise: None,
            returned: None,
            all,
            field: None,
            given: false,
        })
    }

    /// What one binding says of the object. A construction says the class first,
    /// then the written type, then the return type of the call (0903).
    fn on_binding(
        &self,
        scopes: &Scopes<'c>,
        held: Construction<'c>,
        method: &str,
        steps: usize,
    ) -> Option<Made> {
        // What a field holds, not the object of the type (0912).
        match held.source {
            Source::Member(own) => {
                let root = own.map_or(Root::Name(held.class), Root::Own);
                return self.on_path(scopes, root, held.path, held.made_at, method);
            }
            Source::Parameter | Source::Typed if held.path.len > 0 => {
                let found = scopes.shape_at(held.class, held.made_at)?;
                return scopes.of_fields(held.class, found, held.path.names(), method);
            }
            _ => {}
        }
        // `lib.Kit()` is a call until the module shows the class (0904).
        let through = || {
            held.call
                .and_then(|call| self.on_made_through(scopes, call, method))
        };
        let said = match held.source {
            Source::Made => {
                let made = scopes.class_at(held.class, held.made_at).and_then(|found| {
                    self.method_on(scopes, held.class, found, held.made_at, method)
                });
                let typed = held
                    .or_type
                    .and_then(|(class, written)| self.on_type(scopes, class, written, method));
                or_else(made, typed)
            }
            // What is made decides before the written type, as for a plain name.
            Source::Typed => or_else(
                through(),
                self.on_type(scopes, held.class, held.made_at, method),
            ),
            Source::Parameter => self.on_type(scopes, held.class, held.made_at, method),
            Source::Returned => through(),
            Source::Member(_) => None,
        };
        let returned = held
            .call
            .and_then(|call| self.on_returned(scopes, call, method, steps));
        or_else(said, returned)
    }

    /// The call of `method` on what the fields `path` of `root` hold, where
    /// `root` is read at `at` (0912).
    fn on_path(
        &self,
        scopes: &Scopes<'c>,
        root: Root<'c>,
        path: Chain<'c>,
        at: usize,
        method: &str,
    ) -> Option<Made> {
        let (mut root, mut path, mut at) = (root, path, at);
        // `const b = a.x` behind `const a = b.x` ends here too.
        for _ in 0..MAX_STEPS {
            let name = match root {
                Root::Own(class) => {
                    let (first, rest) = path.names().split_first()?;
                    if rest.is_empty() {
                        return self.on_field(scopes, class, first, method);
                    }
                    let held = self.held(scopes, class, first)?;
                    return scopes.of_fields(held.class, held.found, rest, method);
                }
                Root::Name(name) => name,
            };
            let one = scopes.variable(name, at)?;
            let all = one.path.then(path.names())?;
            let found = match one.source {
                Source::Parameter | Source::Typed => scopes.shape_at(one.class, one.made_at),
                Source::Made => scopes.class_at(one.class, one.made_at),
                Source::Member(own) => {
                    root = own.map_or(Root::Name(one.class), Root::Own);
                    path = all;
                    at = one.made_at;
                    continue;
                }
                Source::Returned => None,
            };
            return scopes.of_fields(one.class, found?, all.names(), method);
        }
        None
    }

    /// The call of `method` on the object of `lib.Kit()` of Python, whose class
    /// is behind a module (0904). An awaited call is no construction.
    fn on_made_through(&self, scopes: &Scopes<'c>, call: Call<'c>, method: &str) -> Option<Made> {
        if call.awaited || !fields::dotted(call.callee) {
            return None;
        }
        let at = call.span.0;
        let found = scopes.class_at(call.callee, at)?;
        self.method_on(scopes, call.callee, found, at, method)
    }

    /// The call of `method` on what the call `object` gives, which stands in
    /// front of it: the class that it makes, else its return type (0908).
    fn on_object(
        &self,
        scopes: &Scopes<'c>,
        object: Call<'c>,
        method: &str,
        steps: usize,
    ) -> Option<Made> {
        // Only `new` makes an object of a script (0907).
        if !scopes.python {
            if scopes.objects.constructions.contains(&object.span) {
                return self.on_construction(scopes, object, method);
            }
            return self.on_returned(scopes, object, method, steps);
        }
        let named = fields::identifier(object.callee) || fields::dotted(object.callee);
        let made = (!object.awaited && named).then_some(object.span.0);
        let made = made.and_then(|at| {
            let found = scopes.class_at(object.callee, at)?;
            self.method_on(scopes, object.callee, found, at, method)
        });
        or_else(made, self.on_returned(scopes, object, method, steps))
    }

    /// The call of `method` on `new Kit()` or `new ns.Kit()` of a script that
    /// stands in a row of calls (0907).
    fn on_construction(&self, scopes: &Scopes<'c>, object: Call<'c>, method: &str) -> Option<Made> {
        let at = object.span.0;
        let Some((module, class)) = object.callee.split_once('.') else {
            let found = scopes.class_at(object.callee, at)?;
            return self.method_on(scopes, object.callee, found, at, method);
        };
        if class.contains('.') || scopes.objects.patched.contains(&(class, method)) {
            return None;
        }
        let from = scopes.find(module, at);
        (!from.is_empty()).then(|| Made {
            within: Some(class.to_string()),
            ..Made::of(method, from)
        })
    }

    /// The object or class in front of a call of a script, as [`Self::on_receiver`]
    /// (0907): what the walk noted of the object, else a variable or a class.
    fn on_script_receiver(
        &self,
        scopes: &Scopes<'c>,
        call: Call<'c>,
        path: &str,
        method: &str,
        steps: usize,
    ) -> Option<Made> {
        let at = call.span.0;
        match scopes.objects.receivers.get(&call.span).copied() {
            Some(fields::Receiver::Field { class, name }) => {
                self.on_field(scopes, class, name, method)
            }
            Some(fields::Receiver::Name(name)) => self.on_held(scopes, name, at, method, steps),
            Some(fields::Receiver::Path { root, path }) => {
                self.on_path(scopes, root, path, at, method)
            }
            Some(fields::Receiver::Own(class)) => {
                let name = *scopes.objects.script_names.get(&class)?;
                self.method_on(scopes, name, (Some(class), Vec::new()), at, method)
            }
            None if path.contains('.') => None,
            None if scopes.variables(path, at).is_some() => {
                self.on_held(scopes, path, at, method, steps)
            }
            // `Kit.create()`: a method of the class itself.
            None => {
                let (declared_at, from) = scopes.class_at(path, at)?;
                if scopes.objects.patched.contains(&(path, method)) {
                    return None;
                }
                Some(Made {
                    own: declared_at.map(|_| path.to_string()),
                    on_class: true,
                    ..Made::of(method, from)
                })
            }
        }
    }

    /// The call of `method` on what `call` returns (0903): how the calling file
    /// names the function. Its return type is read where it is declared.
    fn on_returned(
        &self,
        scopes: &Scopes<'c>,
        call: Call<'c>,
        method: &str,
        steps: usize,
    ) -> Option<Made> {
        // A script has no return type outside TypeScript (0907).
        if steps >= MAX_STEPS || (!scopes.python && !self.typed_script()) {
            return None;
        }
        let at = call.span.0;
        // A line break can stand before or after the dot.
        let (path, name) = match call.callee.rsplit_once('.') {
            Some((path, name)) => (Some(path.trim_end()), name.trim_start()),
            None => (None, call.callee),
        };
        // `a().b` is no module and no function, only a method of what `a()`
        // gives (0908). Its long text is not looked up either.
        let on_call = scopes.objects.calls.contains_key(&call.span);
        let function = match path {
            _ if on_call => None,
            None => scopes.function_at(name, at).map(|from| (from, false)),
            // `lib.make()` of a module.
            Some(path) => {
                let patched = scopes.objects.patched.contains(&(path, name));
                let from = scopes.find(path, at);
                (!patched && !from.is_empty()).then_some((from, true))
            }
        }
        .map(|(from, through)| Called {
            name: name.to_string(),
            from,
            through,
        });
        let on = |asked: &str| {
            let path = path?;
            self.on_receiver(scopes, call, path, asked, steps + 1)
                .map(Box::new)
        };
        let by_method = on(name);
        if function.is_none() && by_method.is_none() {
            return None;
        }
        // `Self` is the class of the object that the call is made on.
        let object = by_method.as_ref().and_then(|_| on(method));
        let mut replaced: Vec<String> = scopes
            .objects
            .patched
            .iter()
            .filter(|(_, patched)| *patched == method)
            .map(|(object, _)| object.to_string())
            .collect();
        replaced.sort_unstable();
        Some(Made {
            method: method.to_string(),
            own: None,
            above: None,
            from: Vec::new(),
            within: None,
            on_class: false,
            only: false,
            typed: false,
            otherwise: None,
            returned: Some(Box::new(Returned {
                awaited: call.awaited,
                function,
                method: by_method,
                object,
                replaced,
            })),
            all: Vec::new(),
            field: None,
            given: false,
        })
    }

    /// The object or class `path` in front of `call`, asked for `method`.
    fn on_receiver(
        &self,
        scopes: &Scopes<'c>,
        call: Call<'c>,
        path: &str,
        method: &str,
        steps: usize,
    ) -> Option<Made> {
        let at = call.span.0;
        // `Kit().create()` and `a().b().c()`.
        if let Some(&object) = scopes.objects.calls.get(&call.span) {
            return self.on_object(scopes, object, method, steps);
        }
        if !scopes.python {
            return self.on_script_receiver(scopes, call, path, method, steps);
        }
        if let Some(field) = path.strip_prefix("self.").filter(|f| !f.contains('.')) {
            return self.on_self_field(scopes, at, field, method);
        }
        if !path.contains('.') {
            if scopes.variables(path, at).is_some() {
                return self.on_held(scopes, path, at, method, steps);
            }
            // `self.create()` and `cls.create()` of a method.
            if let Some(made) = self.on_own(scopes, at, path, method) {
                return Some(made);
            }
        }
        self.on_class(scopes, call.callee, at, method)
    }

    /// The call of `method` on the class `class` or an object of it, of which
    /// [`Scopes::class_at`] says `found` at `made_at`.
    fn method_on(
        &self,
        scopes: &Scopes<'c>,
        class: &str,
        found: (Option<usize>, Vec<ModuleRef>),
        made_at: usize,
        method: &str,
    ) -> Option<Made> {
        if scopes.objects.patched.contains(&(class, method)) {
            return None;
        }
        let (declared_at, from) = found;
        // `lib.Kit` of Python is the class `Kit` that the module `lib` gives
        // (0904).
        let within = class.rsplit_once('.').map(|(_, last)| last);
        if within.is_some_and(|last| scopes.objects.patched.contains(&(last, method))) {
            return None;
        }
        // The file replaces a method of a class from elsewhere. For one of its
        // own, the row of the file says it.
        if declared_at.is_none() && scopes.objects.prototyped.contains(&(class, method)) {
            return None;
        }
        let mut made = Made {
            method: method.to_string(),
            own: declared_at.map(|_| class.to_string()),
            above: None,
            from,
            within: within.map(str::to_string),
            on_class: false,
            only: false,
            typed: false,
            otherwise: None,
            returned: None,
            all: Vec::new(),
            field: None,
            given: false,
        };
        if let Some(declared_at) = declared_at {
            self.above(&mut made, scopes, class, (declared_at, made_at))?;
        }
        Some(made)
    }

    /// The class above `class` of the file that `this.name` or `self.name` in it
    /// would reach (0816, 0823), by the same rules. `at` is where the class is
    /// declared and where the object is made. `None` when the call has no
    /// target: the class has the name for itself only, as `static`, and no
    /// class above it has it.
    fn above(
        &self,
        made: &mut Made,
        scopes: &Scopes<'c>,
        class: &str,
        at: (usize, usize),
    ) -> Option<()> {
        let (declared_at, made_at) = at;
        // The marks know which names are private, to the class only.
        let mut static_only = false;
        let mark = if scopes.python {
            self.python_classes
                .get_or_init(|| read_self_classes(self.content))
                .as_ref()
                .and_then(|classes| classes.mark_of(class, &made.method))
        } else {
            self.script_classes
                .get_or_init(|| ScriptClasses::read(self.path, self.content))
                .as_ref()
                .and_then(|classes| {
                    static_only = classes.static_only(declared_at, &made.method);
                    classes.mark_of(declared_at, &made.method)
                })
        };
        let mut found = false;
        match mark.as_deref().and_then(this_mark) {
            Some(ThisMark::Own(name)) => {
                if let Some((owner, _)) = name.rsplit_once('.')
                    && owner != class
                    && !scopes
                        .objects
                        .patched
                        .contains(&(owner, made.method.as_str()))
                {
                    found = true;
                    // A `static` name of the class is not asked.
                    if static_only {
                        made.own = Some(owner.to_string());
                    } else {
                        made.above = Some(owner.to_string());
                    }
                }
            }
            Some(ThisMark::Base(base)) => {
                found = true;
                made.from = if scopes.python {
                    let classes = self.python_classes.get().and_then(Option::as_ref);
                    made.only = classes.is_some_and(|classes| classes.is_beside_others(base));
                    scopes.find_top(base)
                } else {
                    scopes.find(base, made_at)
                };
                if static_only {
                    made.own = None;
                }
            }
            None => {}
        }
        (found || !static_only).then_some(())
    }

    /// The modules, or names of modules, that the receiver of `call` can be;
    /// empty when it is none. That of `new List().push()` is `List` (0818).
    /// With what the name surely is not.
    pub(crate) fn of(&self, call: &CallEdge) -> (Vec<ModuleRef>, Hidden) {
        let nothing = || (Vec::new(), Hidden::default());
        let handed = call.evidence.starts_with(VALUE_EVIDENCE);
        // `<ns.Row />` has a receiver too; a plain tag has none.
        let tag = call.evidence.starts_with("jsx:");
        if !handed && !tag && !call.evidence.starts_with("method_call:") {
            return nothing();
        }
        let receiver = match this_mark(&call.evidence) {
            // `this.name` of an imported base class (0816).
            Some(ThisMark::Base(base)) => Some(base),
            Some(ThisMark::Own(_)) => None,
            None => match call.callee_name.rsplit_once('.') {
                Some((receiver, _)) => Some(receiver),
                None => constructed(&call.evidence),
            },
        };
        let (Some(receiver), Some(at)) = (receiver, call.at) else {
            return nothing();
        };
        // A parameter can hide a class also in a file that imports nothing.
        if constructed(&call.evidence).is_none()
            && !*self
                .imports
                .get_or_init(|| imports_something(self.path, self.content))
        {
            return nothing();
        }
        self.read
            .get_or_init(|| read(self.path, self.content))
            .as_ref()
            .map_or_else(nothing, |scopes| {
                (scopes.find(receiver, at), scopes.hidden(receiver, at))
            })
    }

    /// What `X` of `X.name()` in a script can be when it is an object that a
    /// module holds (0911): an imported name, `logger.info()`, or a name behind
    /// a module, `all.logger.info()`. `None` for Python, whose `made` says it,
    /// and where the file gives the method or the name another value.
    pub(crate) fn object(&self, call: &CallEdge) -> Option<Made> {
        let evidence = call.evidence.as_str();
        if call.call_kind != CallKind::MethodCall
            || !evidence.starts_with("method_call:")
            || this_mark(evidence).is_some()
            || init_mark(evidence).is_some()
            || constructed(evidence).is_some()
            || file_family(self.path) != Some(Family::Script)
            || !*self
                .imports
                .get_or_init(|| imports_something(self.path, self.content))
        {
            return None;
        }
        let at = call.at?;
        let (receiver, method) = call.callee_name.rsplit_once('.')?;
        let (first, name) = match receiver.split_once('.') {
            Some((first, name)) => (first, Some(name)),
            None => (receiver, None),
        };
        if name.is_some_and(|name| name.contains('.')) {
            return None;
        }
        let scopes = self
            .read
            .get_or_init(|| read(self.path, self.content))
            .as_ref()?;
        let objects = &scopes.objects;
        let last = name.unwrap_or(first);
        if objects.patched.contains(&(last, method))
            || objects.gives(receiver, method)
            || objects.prototyped.contains(&(last, method))
            || name.is_some_and(|name| objects.patched.contains(&(first, name)))
        {
            return None;
        }
        let mut from = scopes.find(first, at);
        // A name behind a module needs the module as a whole; without one, a
        // module as a whole is no object.
        from.retain(|of| of.member.is_none() == name.is_some());
        (!from.is_empty()).then(|| Made {
            within: name.map(str::to_string),
            on_class: true,
            ..Made::of(method, from)
        })
    }

    /// Whether `X` of `X.name` in a script surely means the function, class or
    /// namespace `X` that the file declares (0846, 0900). `has` says whether
    /// the file has a row of that name, so that no other file is read for this.
    pub(crate) fn declares(&self, call: &CallEdge, has: impl FnOnce(&str) -> bool) -> bool {
        let Some((name, _)) = call.callee_name.split_once('.') else {
            return false;
        };
        if !has(&format!("{GIVEN_MEMBER}{}", call.callee_name)) {
            return false;
        }
        let Some(at) = call.at else {
            return false;
        };
        self.read
            .get_or_init(|| read(self.path, self.content))
            .as_ref()
            .is_some_and(|scopes| !scopes.python && scopes.declares(name, at))
    }

    /// The imports that the class of a construction can be: `Kit` of `Kit()` in
    /// Python and of `new Kit()` in a script, `ns` of `new ns.Kit()`, or the
    /// base class of its mark. With whether a parameter or a local of a script
    /// has the name of a marked class of the file (0822).
    pub(crate) fn of_class(&self, call: &CallEdge) -> (Vec<ModuleRef>, bool) {
        let evidence = call.evidence.as_str();
        let mark = init_mark(evidence);
        let python = file_family(self.path) == Some(Family::Python);
        let plain = !call.callee_name.contains('.');
        let constructs = if python {
            plain && evidence.starts_with("call_expr:") && !evidence.starts_with(LOADED_CALL)
        } else {
            // `new a.b.Kit()` is not followed.
            evidence.starts_with("new_expr:")
                && call.callee_name.matches('.').count() <= 1
                && !evidence.ends_with(ITSELF_EVIDENCE)
                && !evidence.ends_with(OWN_EVIDENCE)
        };
        let nothing = (Vec::new(), false);
        let Some(at) = call.at.filter(|_| constructs || mark.is_some()) else {
            return nothing;
        };
        let made = made_mark(evidence).is_some();
        if mark.is_none()
            && !made
            && !*self
                .imports
                .get_or_init(|| imports_something(self.path, self.content))
        {
            return nothing;
        }
        let Some(scopes) = self
            .read
            .get_or_init(|| read(self.path, self.content))
            .as_ref()
        else {
            return nothing;
        };
        // A parameter or a local of a script can have the name of the class.
        let shadowed =
            || evidence.starts_with("new_expr:") && scopes.hidden(&call.callee_name, at).class;
        match mark {
            // The marks are given only where the name of the base is bound once
            // in a script, or means that of the module in Python.
            Some(InitMark::Base(base)) if python => (scopes.find_top(base), false),
            Some(InitMark::Base(base)) => (scopes.find(base, at), made && shadowed()),
            Some(InitMark::Own(_)) => (Vec::new(), shadowed()),
            None if made => (Vec::new(), shadowed()),
            None => {
                let name = call.callee_name.split('.').next().unwrap_or_default();
                (scopes.find(name, at), false)
            }
        }
    }

    /// What imports give the plain name that `call` of a script calls or hands
    /// over, where it stands (0817). Also that of a local, whose call is
    /// `DYNAMIC`: what gives it can be the import of a function.
    pub(crate) fn of_plain(&self, call: &CallEdge) -> Vec<ModuleRef> {
        let evidence = call.evidence.as_str();
        let plain = [VALUE_EVIDENCE, "call_expr:", "new_expr:", "jsx:"];
        if call.callee_name.contains('.')
            || !plain.iter().any(|start| evidence.starts_with(start))
            || evidence.starts_with(LOADED_CALL)
            || evidence.ends_with(ITSELF_EVIDENCE)
            || evidence.ends_with(OWN_EVIDENCE)
            || file_family(self.path) != Some(Family::Script)
            || !*self
                .imports
                .get_or_init(|| imports_something(self.path, self.content))
        {
            return Vec::new();
        }
        let Some(at) = call.at else {
            return Vec::new();
        };
        let mut found = self
            .read
            .get_or_init(|| read(self.path, self.content))
            .as_ref()
            .map_or_else(Vec::new, |scopes| scopes.find(&call.callee_name, at));
        // A module as a whole is followed here for a local only: an import of
        // the file has its own rules (0814).
        if call.call_kind != CallKind::Dynamic && found.iter().any(|of| of.member.is_none()) {
            found.clear();
        }
        found
    }
}

impl<'c> Scopes<'c> {
    /// The class and the place of the construction that the variable `name`
    /// surely holds at `at`, where it is bound once (0845).
    fn variable(&self, name: &str, at: usize) -> Option<Construction<'c>> {
        match self.variables(name, at)? {
            (bound, &[one]) if bound.places.len() == 1 => Some(one),
            _ => None,
        }
    }

    /// [`Self::type_at`], or an object type alias of the file, whose fields are
    /// read (0912).
    fn shape_at(&self, name: &str, at: usize) -> Option<(Option<usize>, Vec<ModuleRef>)> {
        self.type_at(name, at).or_else(|| {
            let start = *self.objects.types.aliases.get(name)?;
            (!self.objects.types.hides(name, at)).then(|| (Some(start), Vec::new()))
        })
    }

    /// The call of `method` on what the fields `path` hold of an object of the
    /// type `name`, of which [`Self::shape_at`] says `found` (0912). The fields
    /// are read by the rows of the file that declares the type.
    fn of_fields(
        &self,
        name: &str,
        found: (Option<usize>, Vec<ModuleRef>),
        path: &[&str],
        method: &str,
    ) -> Option<Made> {
        let last = *path.last()?;
        if self.objects.replaced.contains(&(last, method))
            || self.objects.deep.contains(&(last, Some(method)))
            || self.objects.deep.contains(&(last, None))
        {
            return None;
        }
        let (declared_at, from) = found;
        // The rows are of the types outside any block.
        let outside = |at: usize| {
            self.objects.types.interfaces.get(name) == Some(&at)
                || self.objects.types.aliases.get(name) == Some(&at)
                || self.scopes[0]
                    .names
                    .get(name)
                    .and_then(|bound| bound.places.first())
                    .is_some_and(|place| place.0 == at)
        };
        if declared_at.is_some_and(|at| !outside(at)) {
            return None;
        }
        let written = self.objects.patched.iter().chain(&self.objects.prototyped);
        let mut replaced: Vec<String> = written
            .filter(|(_, written)| *written == method)
            .map(|(object, _)| object.to_string())
            .collect();
        replaced.sort_unstable();
        replaced.dedup();
        Some(Made {
            own: declared_at.map(|_| name.to_string()),
            typed: true,
            field: Some(Box::new(OfField {
                path: path.iter().map(|name| name.to_string()).collect(),
                replaced,
            })),
            ..Made::of(method, from)
        })
    }

    /// The bindings of the nearest `name` around `at` that say a class, when
    /// every binding of its scope is one of them or `name = None` (0905). A
    /// script has one binding only. A class body of Python is not read, and for
    /// code that runs there a name of it hides the ones around it.
    fn variables(&self, name: &str, at: usize) -> Option<(&Name, &[Construction<'c>])> {
        let mut open = self.innermost(at);
        let mut in_function = false;
        while let Some(i) = open {
            let scope = &self.scopes[i];
            if self.python && scope.kind == Kind::Class {
                if !in_function && scope.names.contains_key(name) {
                    return None;
                }
            } else if let Some((&key, bound)) = scope.names.get_key_value(name) {
                let made = self.objects.variables.get(&(i, key))?.as_slice();
                let last = made.last()?;
                // TypeScript checks what is assigned to a typed parameter or
                // variable (0907).
                let checked =
                    !self.python && matches!(last.source, Source::Parameter | Source::Typed);
                let again = !self.python && self.reassigned.contains(name);
                if !checked && (self.objects.dropped.contains(name) || again) {
                    return None;
                }
                let most = if self.python { MAX_BINDINGS } else { 1 };
                // A script has no `None` beside its one binding.
                if made.len() > most
                    || (!self.python && bound.places.len() != 1)
                    || !bound.modules.is_empty()
                    || bound.lifted_other.is_some()
                {
                    return None;
                }
                // Every place of the name says a class or is `None`, and every
                // class that is said has its place.
                let said = |place: usize| made.iter().any(|one| one.at == place);
                let all =
                    bound.places.iter().all(|&(place, left)| {
                        said(place) || (self.python && left == Left::Nothing)
                    }) && made.iter().all(|one| {
                        let found = bound.places.binary_search_by_key(&one.at, |place| place.0);
                        found.is_ok()
                    });
                // In the same run of the code, an object is made first.
                let before = in_function || made.iter().any(|one| one.at < at);
                // The default of an earlier parameter does not see it, in Python no default.
                let seen = made.iter().all(|one| at >= one.after);
                return (all && before && seen).then_some((bound, made));
            }
            in_function |= scope.runs_later(at);
            open = scope.parent;
        }
        None
    }

    /// Where the function `name` that is called at `at` can come from (0903):
    /// the imports of it, or none for a function of the file or of a star
    /// import. `None` when a parameter or a local has the name.
    fn function_at(&self, name: &str, at: usize) -> Option<Vec<ModuleRef>> {
        if self.objects.dropped.contains(name) {
            return None;
        }
        let first = self.innermost(at);
        let mut open = first;
        let mut in_function = false;
        while let Some(i) = open {
            let scope = &self.scopes[i];
            let around = scope.kind == Kind::Class && first != Some(i);
            if around && !in_function && scope.names.contains_key(name) {
                return None;
            }
            if !around && let Some(bound) = scope.names.get(name) {
                if !bound.modules.is_empty() {
                    let from = self.find(name, at);
                    return (!from.is_empty()).then_some(from);
                }
                return (i == 0).then(Vec::new);
            }
            in_function |= scope.runs_later(at);
            open = scope.parent;
        }
        Some(Vec::new())
    }

    /// What the class `name` is at `at`: where it is declared when the file
    /// declares it, else the imports that it can be (0845). For `lib.Kit` of
    /// Python these are the modules that `lib` can be (0904). `None` for
    /// anything else.
    fn class_at(&self, name: &str, at: usize) -> Option<(Option<usize>, Vec<ModuleRef>)> {
        if self.python && name.contains('.') {
            return self.class_through(name, at).map(|from| (None, from));
        }
        if !self.python && self.reassigned.contains(name) {
            return None;
        }
        let first = self.innermost(at);
        let mut open = first;
        let mut in_function = false;
        while let Some(i) = open {
            let scope = &self.scopes[i];
            if self.python && i != 0 && scope.globals.contains(name) {
                open = Some(0);
                continue;
            }
            let around = scope.kind == Kind::Class && first != Some(i);
            if around && !in_function && scope.names.contains_key(name) {
                return None;
            }
            if !around && let Some(bound) = scope.names.get(name) {
                if !bound.modules.is_empty() {
                    let from = self.find(name, at);
                    return (!from.is_empty()).then_some((None, from));
                }
                // Python's rows of the file say whether it is a plain class. They
                // do not see `:=` or `except .. as` of the name.
                let own = if self.python {
                    i == 0 && bound.places.len() == 1
                } else {
                    bound.own
                        && !bound.loaded
                        && bound.places.len() == 1
                        && !self.twice.contains(name)
                };
                let declared_at = bound.places.first().filter(|_| own)?.0;
                return Some((Some(declared_at), Vec::new()));
            }
            in_function |= scope.runs_later(at);
            open = scope.parent;
        }
        None
    }

    /// The modules that the name of a Python file is outside any function and class.
    fn find_top(&self, name: &str) -> Vec<ModuleRef> {
        self.scopes[0]
            .names
            .get(name)
            .map_or_else(Vec::new, |found| {
                self.modules_of(&self.scopes[0], found, name, usize::MAX, false)
            })
    }

    fn innermost(&self, at: usize) -> Option<usize> {
        let after = self.order.partition_point(|&i| self.scopes[i].start <= at);
        let mut open = self.order[..after].last().copied();
        while let Some(i) = open {
            if at < self.scopes[i].end {
                return Some(i);
            }
            open = self.scopes[i].parent;
        }
        None
    }

    fn find(&self, receiver: &str, at: usize) -> Vec<ModuleRef> {
        let root = receiver.split('.').next().unwrap_or(receiver);
        // A script has a module by one name only.
        if !self.python && (root != receiver || self.reassigned.contains(root)) {
            return Vec::new();
        }
        let first = self.innermost(at);
        let mut open = first;
        let mut in_function = false;
        while let Some(i) = open {
            let scope = &self.scopes[i];
            if self.python && i != 0 && scope.globals.contains(root) {
                in_function |= scope.kind == Kind::Function;
                open = Some(0);
                continue;
            }
            // Only the code of a class body itself sees its names.
            if (scope.kind != Kind::Class || first == Some(i))
                && let Some(name) = scope.names.get(root)
            {
                return self.modules_of(scope, name, receiver, at, in_function);
            }
            in_function |= scope.kind == Kind::Function;
            open = scope.parent;
        }
        Vec::new()
    }

    /// Whether the nearest `name` around `at` is the one function or class of
    /// the file.
    fn declares(&self, name: &str, at: usize) -> bool {
        if self.reassigned.contains(name) || self.twice.contains(name) {
            return false;
        }
        let mut open = self.innermost(at);
        while let Some(i) = open {
            if let Some(bound) = self.scopes[i].names.get(name) {
                return i == 0 && bound.own && bound.modules.is_empty() && bound.places.len() == 1;
            }
            open = self.scopes[i].parent;
        }
        false
    }

    /// What `name` at `at` of a script surely is not (0818).
    fn hidden(&self, name: &str, at: usize) -> Hidden {
        let mut open = self.innermost(at);
        while let Some(i) = open.filter(|_| !self.python) {
            if let Some(bound) = self.scopes[i].names.get(name) {
                let local = i != 0;
                let outer = self.scopes[0].names.get(name);
                let outer = outer.is_some_and(|outer| outer.modules != bound.modules);
                return Hidden {
                    // The import that the file is known by is the outer one.
                    import: local && (outer || !bound.loaded),
                    // `Kit.prototype.name = ..` can add to an imported class.
                    class: !bound.own && (local || (bound.loaded && self.own.contains(name))),
                    loaded: bound.loaded,
                    declared: false,
                };
            }
            open = self.scopes[i].parent;
        }
        Hidden::default()
    }

    fn modules_of(
        &self,
        scope: &Scope,
        name: &Name,
        receiver: &str,
        at: usize,
        in_function: bool,
    ) -> Vec<ModuleRef> {
        // A module and a class body of Python run from top to bottom.
        let runs_once = self.python && matches!(scope.kind, Kind::Module | Kind::Class);
        let modules = if runs_once && !in_function {
            name.modules_at(at)
        } else if name.other {
            Vec::new()
        } else if runs_once {
            name.modules_after()
        } else {
            name.modules.iter().collect()
        };
        if modules.is_empty() {
            return Vec::new();
        }
        if receiver.contains('.') {
            let reachable =
                scope.dotted.contains(receiver) && modules.iter().all(|imported| imported.plain);
            return if reachable {
                vec![ModuleRef {
                    module: receiver.to_string(),
                    member: None,
                }]
            } else {
                Vec::new()
            };
        }
        modules
            .into_iter()
            .map(|imported| imported.of.clone())
            .collect()
    }
}

/// What to try first, and after it.
fn or_else(first: Option<Made>, then: Option<Made>) -> Option<Made> {
    let Some(mut first) = first else {
        return then;
    };
    let rest = first.otherwise.take().map(|next| *next);
    first.otherwise = or_else(rest, then).map(Box::new);
    Some(first)
}

/// What stands inside brackets and `await`, and whether there was an `await`.
fn behind(mut value: Node<'_>) -> Option<(Node<'_>, bool)> {
    let mut awaited = false;
    while matches!(
        value.kind(),
        "parenthesized_expression" | "await" | "named_expression"
    ) {
        awaited |= value.kind() == "await";
        value = match value.kind() {
            // `(kit := make())` is what `make` gives (0908).
            "named_expression" => value.child_by_field_name("value")?,
            _ => *parts(value).first()?,
        };
    }
    Some((value, awaited))
}

/// The call that the value of an assignment of Python is, also with `await`
/// (0903). Its callee is made of names only, or it is a method of a call, as
/// `Kit().create` and `a().b().c` (0908).
fn call_of<'c>(value: Node, content: &'c str) -> Option<Call<'c>> {
    let (value, awaited) = behind(value)?;
    if value.kind() != "call" {
        return None;
    }
    let function = value.child_by_field_name("function")?;
    let callee = text(function, content);
    let names = callee
        .split('.')
        .all(|part| !part.is_empty() && part.chars().all(|c| c.is_alphanumeric() || c == '_'));
    let on_call = function.kind() == "attribute"
        && function
            .child_by_field_name("object")
            .and_then(behind)
            .is_some_and(|(object, _)| object.kind() == "call");
    ((names && callee != "super") || on_call).then_some(Call {
        callee,
        span: (value.start_byte(), value.end_byte()),
        awaited,
    })
}

fn text<'c>(node: Node, content: &'c str) -> &'c str {
    node.utf8_text(content.as_bytes()).unwrap_or_default()
}

fn parts(node: Node<'_>) -> Vec<Node<'_>> {
    let mut cursor = node.walk();
    node.named_children(&mut cursor)
        .filter(|part| !part.is_extra())
        .collect()
}

/// What the walk over a file has found.
struct Walk<'c> {
    content: &'c str,
    scopes: Vec<Scope<'c>>,
    found: Vec<Found<'c>>,
    reassigned: HashSet<&'c str>,
    objects: Objects<'c>,
    /// The `def`s of Python under `staticmethod` (`true`) or `classmethod`,
    /// by where they start.
    unbound: HashMap<usize, bool>,
    /// The places of fields, given to their classes at the end.
    raw: Vec<fields::Raw<'c>>,
}

impl<'c> Walk<'c> {
    fn open(&mut self, node: Node, parent: Option<usize>, kind: Kind) -> usize {
        self.scopes.push(Scope {
            start: node.start_byte(),
            end: node.end_byte(),
            body: node.start_byte(),
            parent,
            kind,
            names: HashMap::new(),
            globals: HashSet::new(),
            nonlocals: HashSet::new(),
            dotted: HashSet::new(),
            method: None,
        });
        self.scopes.len() - 1
    }

    fn bind(&mut self, scope: usize, name: &'c str, to: To<'c>, at: usize) {
        self.found.push(Found {
            scope,
            name,
            to,
            at,
        });
    }

    fn others(&mut self, scope: usize, names: Vec<&'c str>, at: usize) {
        for name in names {
            self.bind(scope, name, To::Other, at);
        }
    }

    /// A class or function of a script by its name.
    fn own(&mut self, scope: usize, name: &'c str, at: usize) {
        let own = Given {
            own: true,
            ..Given::default()
        };
        self.bind(scope, name, To::Value(own), at);
    }

    /// `import { member as name } from 'module'` of a script (0818).
    fn member(&mut self, scope: usize, name: &'c str, of: (&str, &str), at: usize) {
        let imported = Imported {
            of: ModuleRef {
                module: of.0.to_string(),
                member: Some(of.1.to_string()),
            },
            plain: false,
        };
        self.bind(scope, name, To::Module(imported, usize::MAX), at);
    }

    fn module(&mut self, scope: usize, name: &'c str, module: &str, at: usize, until: usize) {
        let imported = Imported {
            of: ModuleRef {
                module: module.to_string(),
                member: None,
            },
            plain: false,
        };
        self.bind(scope, name, To::Module(imported, until), at);
    }

    /// Put each binding into its scope, once `global` is known everywhere.
    fn finish(mut self, python: bool) -> Scopes<'c> {
        // The last `name = None` of a name counts.
        let mut cleared: HashMap<(usize, &'c str), usize> = HashMap::new();
        let imported: HashSet<&'c str> = self
            .found
            .iter()
            .filter(|found| match &found.to {
                To::Module(..) => true,
                To::Value(given) => given.loaded,
                _ => false,
            })
            .map(|found| found.name)
            .collect();
        let mut own = HashSet::new();
        let mut twice = HashSet::new();
        for found in std::mem::take(&mut self.found) {
            let mut scope = found.scope;
            if python && self.scopes[scope].globals.contains(found.name) {
                scope = 0;
            } else if python && self.scopes[scope].nonlocals.contains(found.name) {
                while let Some(parent) = self.scopes[scope].parent {
                    scope = parent;
                    if self.scopes[scope].kind == Kind::Function {
                        break;
                    }
                }
            }
            // Bound from inside a function, nobody knows when.
            let here = scope == found.scope;
            let ordered = matches!(self.scopes[scope].kind, Kind::Module | Kind::Class);
            let name = self.scopes[scope].names.entry(found.name).or_default();
            if let To::Value(given) = &found.to {
                name.own |= given.own;
                name.loaded |= given.loaded || given.from.iter().any(|of| imported.contains(of));
                if given.own && !own.insert(found.name) {
                    twice.insert(found.name);
                }
            }
            match found.to {
                To::Module(imported, until) => {
                    name.loaded = true;
                    let which = name.modules.iter().position(|m| *m == imported);
                    let which = which.unwrap_or_else(|| {
                        name.modules.push(imported);
                        name.modules.len() - 1
                    });
                    if here {
                        name.places.push((found.at, Left::Module { until, which }));
                    } else {
                        match name.lifted.iter_mut().find(|lifted| lifted.1 == which) {
                            Some(lifted) => lifted.0 = lifted.0.min(found.at),
                            None => name.lifted.push((found.at, which)),
                        }
                    }
                }
                To::Other | To::Value(_) => {
                    if here {
                        name.places.push((found.at, Left::Other));
                    } else {
                        let first = name.lifted_other.map_or(found.at, |at| at.min(found.at));
                        name.lifted_other = Some(first);
                    }
                    name.other = true;
                }
                To::Cleared { always } => {
                    name.places.push((found.at, Left::Nothing));
                    name.other |= !ordered;
                    if always && ordered && here {
                        let last = cleared.entry((scope, found.name)).or_default();
                        *last = found.at.max(*last);
                    }
                }
            }
        }
        for scope in &mut self.scopes {
            for name in scope.names.values_mut() {
                name.places.sort_unstable();
            }
        }
        for made in self.objects.variables.values_mut() {
            made.sort_unstable_by_key(|one| one.at);
        }
        // `let kit: Base = new Kit()` that is assigned again is a `Base` (0907).
        for (&(scope, name), made) in &mut self.objects.variables {
            if !self.reassigned.contains(name) {
                continue;
            }
            for one in made {
                if one.source == Source::Made
                    && let Some(&(class, at)) = self.objects.written.get(&(scope, one.at))
                {
                    one.source = Source::Typed;
                    one.class = class;
                    one.made_at = at;
                }
            }
        }
        // A later `name = None` takes the module away.
        for ((scope, name), at) in cleared {
            if let Some(name) = self.scopes[scope].names.get_mut(name)
                && (name.lifted.iter().any(|place| place.0 < at)
                    || name
                        .places
                        .iter()
                        .any(|place| matches!(place.1, Left::Module { .. }) && place.0 < at))
            {
                name.other = true;
            }
        }
        for scope in &self.scopes {
            let declared = scope.globals.iter().chain(&scope.nonlocals);
            self.objects.dropped.extend(declared.copied());
        }
        let mut order: Vec<usize> = (0..self.scopes.len()).collect();
        order.sort_unstable_by_key(|&i| (self.scopes[i].start, Reverse(self.scopes[i].end), i));
        self.objects.types.finish();
        let mut scopes = Scopes {
            scopes: self.scopes,
            order,
            reassigned: self.reassigned,
            own,
            twice,
            objects: self.objects,
            python,
        };
        fields::attribute(&mut scopes, self.raw);
        scopes
    }
}

fn imports_something(path: &str, content: &str) -> bool {
    let python = file_family(path) == Some(Family::Python);
    content.contains("import") || (!python && content.contains("require"))
}

/// `None` for a file of another language or one that cannot be parsed.
fn read<'c>(path: &str, content: &'c str) -> Option<Scopes<'c>> {
    let python = match file_family(path)? {
        Family::Python => true,
        Family::Script => false,
        _ => return None,
    };
    let language: Language = if python {
        tree_sitter_python::LANGUAGE.into()
    } else {
        select_ts_language(Some(Path::new(path)))
    };
    let mut parser = Parser::new();
    parser.set_language(&language).ok()?;
    let tree = crate::index::syntax_tree::parse(&mut parser, content).ok()?;
    let mut walk = Walk {
        content,
        scopes: Vec::new(),
        found: Vec::new(),
        reassigned: HashSet::new(),
        objects: Objects::default(),
        unbound: HashMap::new(),
        raw: Vec::new(),
    };
    let root = tree.root_node();
    let module = walk.open(root, None, Kind::Module);
    // The scope of all of the file, also before its first statement.
    walk.scopes[module].start = 0;
    walk.scopes[module].end = usize::MAX;
    if python {
        walk_python(&mut walk, root);
    } else {
        walk_script(&mut walk, root);
    }
    Some(walk.finish(python))
}

/// Without recursion, as a generated file can nest deeper than the stack. With
/// each node, its scope and where the branch ends that it is in.
fn walk_python(walk: &mut Walk<'_>, root: Node) {
    let content = walk.content;
    let mut nodes = vec![(root, 0usize, usize::MAX)];
    while let Some((node, scope, until)) = nodes.pop() {
        let at = node.start_byte();
        let mut inside = scope;
        match node.kind() {
            "function_definition" | "lambda" => {
                if let Some(name) = node.child_by_field_name("name") {
                    walk.bind(scope, text(name, content), To::Other, at);
                }
                inside = walk.open(node, Some(scope), Kind::Function);
                if let Some(body) = node.child_by_field_name("body") {
                    walk.scopes[inside].body = body.start_byte();
                }
                if let Some(parameters) = node.child_by_field_name("parameters") {
                    let names = parameter_names(parameters, content);
                    walk.others(inside, names, at);
                }
                fields::python_function(walk, node, scope, inside);
            }
            "class_definition" => {
                if let Some(name) = node.child_by_field_name("name") {
                    walk.bind(scope, text(name, content), To::Other, at);
                }
                inside = walk.open(node, Some(scope), Kind::Class);
                fields::python_class(walk, node, inside);
            }
            "list_comprehension"
            | "set_comprehension"
            | "dictionary_comprehension"
            | "generator_expression" => {
                inside = walk.open(node, Some(scope), Kind::Block);
            }
            "decorated_definition" => fields::python_decorated(walk, node),
            "import_statement" => import_python(walk, node, scope, until),
            "import_from_statement" => from_python(walk, node, scope, until),
            "assignment" => {
                assignment_python(walk, node, scope, until == usize::MAX);
                fields::python_assignment(walk, node, scope);
                if let Some(left) = node.child_by_field_name("left") {
                    patched_python(walk, left);
                }
            }
            "call" => {
                call_on_call(walk, node);
                set_python(walk, node);
            }
            "delete_statement" => {
                for target in parts(node) {
                    let mut names = Vec::new();
                    target_names(target, content, &mut names);
                    walk.objects.dropped.extend(names);
                    patched_python(walk, target);
                    fields::python_unsure(walk, target, scope);
                }
            }
            "augmented_assignment" | "for_statement" | "for_in_clause" => {
                if let Some(left) = node.child_by_field_name("left") {
                    patched_python(walk, left);
                    fields::python_unsure(walk, left, scope);
                    let mut names = Vec::new();
                    target_names(left, content, &mut names);
                    walk.others(scope, names, at);
                }
            }
            "named_expression" => {
                if let Some(name) = node.child_by_field_name("name") {
                    // `:=` in a comprehension binds around it.
                    let mut around = scope;
                    while walk.scopes[around].kind == Kind::Block
                        && let Some(parent) = walk.scopes[around].parent
                    {
                        around = parent;
                    }
                    walk.bind(around, text(name, content), To::Other, at);
                }
            }
            "as_pattern" | "except_clause" => {
                if let Some(alias) = node.child_by_field_name("alias") {
                    let mut names = Vec::new();
                    target_names(alias, content, &mut names);
                    walk.others(scope, names, at);
                    // `with .. as kit.run`
                    patched_python(walk, alias);
                    fields::python_unsure(walk, alias, scope);
                }
            }
            "case_clause" => {
                let mut names = Vec::new();
                for pattern in parts(node) {
                    if pattern.kind() == "case_pattern" {
                        capture_names(pattern, content, &mut names);
                    }
                }
                walk.others(scope, names, at);
            }
            "global_statement" => {
                for name in parts(node) {
                    walk.scopes[scope].globals.insert(text(name, content));
                }
            }
            "nonlocal_statement" => {
                for name in parts(node) {
                    walk.scopes[scope].nonlocals.insert(text(name, content));
                }
            }
            _ => {}
        }
        let branches = matches!(
            node.kind(),
            "if_statement"
                | "elif_clause"
                | "else_clause"
                | "try_statement"
                | "except_clause"
                | "except_group_clause"
                | "for_statement"
                | "while_statement"
                | "match_statement"
                | "case_clause"
        ) || node.kind() == "with_statement" && suppresses(node, content);
        let until = match node.kind() {
            "function_definition" | "class_definition" => usize::MAX,
            _ => until,
        };
        let mut cursor = node.walk();
        nodes.extend(node.named_children(&mut cursor).map(|child| {
            // `finally` always runs.
            let until = if branches && child.kind() != "finally_clause" {
                child.end_byte()
            } else {
                until
            };
            (child, inside, until)
        }));
    }
}

fn import_python(walk: &mut Walk<'_>, node: Node, scope: usize, until: usize) {
    let content = walk.content;
    let at = node.start_byte();
    let mut cursor = node.walk();
    let names: Vec<Node> = node.children_by_field_name("name", &mut cursor).collect();
    for name in names {
        if let Some(alias) = name.child_by_field_name("alias")
            && let Some(module) = name.child_by_field_name("name")
        {
            walk.module(
                scope,
                text(alias, content),
                text(module, content),
                at,
                until,
            );
        } else if let Some(first) = name.named_child(0) {
            let path = text(name, content);
            let first = text(first, content);
            let prefixes = path.match_indices('.').map(|(end, _)| &path[..end]);
            walk.scopes[scope].dotted.extend(prefixes.chain([path]));
            let imported = Imported {
                of: ModuleRef {
                    module: first.to_string(),
                    member: None,
                },
                plain: true,
            };
            walk.bind(scope, first, To::Module(imported, until), at);
        }
    }
}

fn from_python(walk: &mut Walk<'_>, node: Node, scope: usize, until: usize) {
    let content = walk.content;
    let at = node.start_byte();
    let Some(module) = node.child_by_field_name("module_name") else {
        return;
    };
    let module = text(module, content);
    let mut cursor = node.walk();
    let names: Vec<Node> = node.children_by_field_name("name", &mut cursor).collect();
    for name in names {
        let member = name.child_by_field_name("name").unwrap_or(name);
        let bound = name.child_by_field_name("alias").unwrap_or(member);
        let imported = Imported {
            of: ModuleRef {
                module: module.to_string(),
                member: Some(text(member, content).to_string()),
            },
            plain: false,
        };
        walk.bind(scope, text(bound, content), To::Module(imported, until), at);
    }
}

fn assignment_python(walk: &mut Walk<'_>, node: Node, scope: usize, always: bool) {
    let content = walk.content;
    let (Some(left), Some(mut value)) = (
        node.child_by_field_name("left"),
        node.child_by_field_name("right"),
    ) else {
        // `name: T` alone binds nothing.
        return;
    };
    while value.kind() == "assignment"
        && let Some(right) = value.child_by_field_name("right")
    {
        value = right;
    }
    let mut names = Vec::new();
    target_names(left, content, &mut names);
    for name in names {
        let to = if value.kind() == "none" {
            To::Cleared { always }
        } else {
            To::Other
        };
        walk.bind(scope, name, to, node.start_byte());
    }
    // `kit = Kit(..)` and `kit: Kit = Kit(..)` (0845), and `kit = make()` or
    // `kit = await client.create()` (0903).
    if left.kind() != "identifier" || node.child_by_field_name("right") != Some(value) {
        return;
    }
    let call = call_of(value, content);
    let class = (value.kind() == "call")
        .then(|| value.child_by_field_name("function"))
        .flatten()
        .filter(|class| class.kind() == "identifier");
    if class.is_none() && call.is_none() {
        return;
    }
    let made = Construction {
        class: class.map_or("", |class| text(class, content)),
        at: node.start_byte(),
        made_at: value.start_byte(),
        after: 0,
        source: if class.is_some() {
            Source::Made
        } else {
            Source::Returned
        },
        or_type: None,
        call,
        path: Chain::default(),
    };
    walk.objects.keep(scope, text(left, content), made);
}

/// `x(..).name(..)`, also with the object in brackets or behind `await`:
/// `Class(..)` (0845), with the module in front of the class (0904), and any
/// other call (0908). Not `super()`.
fn call_on_call(walk: &mut Walk<'_>, node: Node) {
    let content = walk.content;
    let Some(callee) = node.child_by_field_name("function") else {
        return;
    };
    if callee.kind() != "attribute" {
        return;
    }
    let Some((object, awaited)) = callee.child_by_field_name("object").and_then(behind) else {
        return;
    };
    // `handlers[0]()` and `type(x)()` say no name to follow.
    if object.kind() == "call"
        && let Some(function) = object.child_by_field_name("function")
        && matches!(function.kind(), "identifier" | "attribute")
        && text(function, content) != "super"
    {
        walk.objects.calls.insert(
            (node.start_byte(), node.end_byte()),
            Call {
                callee: text(function, content),
                span: (object.start_byte(), object.end_byte()),
                awaited,
            },
        );
    }
}

/// What stands inside brackets, `await`, `!`, `satisfies` and `(kit = ..)` of a
/// script, and whether there was an `await`. An `as` cast is not looked through (0907).
fn behind_script(mut value: Node<'_>) -> Option<(Node<'_>, bool)> {
    let mut awaited = false;
    while matches!(
        value.kind(),
        "parenthesized_expression"
            | "await_expression"
            | "non_null_expression"
            | "satisfies_expression"
            | "assignment_expression"
    ) {
        awaited |= value.kind() == "await_expression";
        value = match value.kind() {
            // `(kit = make())` is what `make` gives.
            "assignment_expression" => value.child_by_field_name("right")?,
            _ => *parts(value).first()?,
        };
    }
    Some((value, awaited))
}

/// The call that `value` of a script is, as [`call_of`] (0907). Its callee is
/// made of names only, such as `this.db.open`, or it is a method of a call or a
/// construction. `require` and `import` load a module.
fn call_of_script<'c>(value: Node, content: &'c str) -> Option<Call<'c>> {
    let (value, awaited) = behind_script(value)?;
    if value.kind() != "call_expression" {
        return None;
    }
    let function = value.child_by_field_name("function")?;
    let on_call = function.kind() == "member_expression"
        && function
            .child_by_field_name("object")
            .and_then(behind_script)
            .is_some_and(|(object, _)| {
                matches!(object.kind(), "call_expression" | "new_expression")
            });
    // The text of a long row is not looked at.
    if !on_call && !matches!(function.kind(), "identifier" | "member_expression") {
        return None;
    }
    let callee = text(function, content);
    let named = || {
        callee.split('.').all(|part| {
            let part = part.trim();
            !part.is_empty()
                && part
                    .chars()
                    .all(|c| c.is_alphanumeric() || matches!(c, '_' | '$' | '#'))
        })
    };
    (on_call || (named() && !matches!(callee, "require" | "import"))).then_some(Call {
        callee,
        span: (value.start_byte(), value.end_byte()),
        awaited,
    })
}

/// `make().name()` and `new Kit().name()` of a script, by the outer call (0907).
fn call_on_call_script(walk: &mut Walk<'_>, node: Node) {
    let content = walk.content;
    let Some(callee) = node.child_by_field_name("function") else {
        return;
    };
    if callee.kind() != "member_expression" {
        return;
    }
    let Some((object, awaited)) = callee.child_by_field_name("object").and_then(behind_script)
    else {
        return;
    };
    let span = (object.start_byte(), object.end_byte());
    let call = match object.kind() {
        "call_expression" => call_of_script(object, content),
        "new_expression" => {
            let Some(class) = object.child_by_field_name("constructor") else {
                return;
            };
            walk.objects.constructions.insert(span);
            Some(Call {
                callee: text(class, content),
                span,
                awaited,
            })
        }
        _ => None,
    };
    if let Some(call) = call {
        let outer = (node.start_byte(), node.end_byte());
        walk.objects.calls.insert(outer, Call { awaited, ..call });
    }
}

/// `setattr(kit, "go", ..)` of Python, as [`written_members`] for a script (0911).
fn set_python(walk: &mut Walk<'_>, call: Node) {
    let content = walk.content;
    let function = call.child_by_field_name("function");
    if !function.is_some_and(|function| text(function, content) == "setattr") {
        return;
    }
    let arguments = call.child_by_field_name("arguments").map(parts);
    if let Some([object, name, ..]) = arguments.as_deref() {
        // `f"go"` and a computed name can be any.
        let name = string_of(*name, content)
            .filter(|name| name.chars().all(|c| c.is_alphanumeric() || c == '_'));
        let object = text(*object, content);
        walk.objects.members_given.insert((object, name));
    }
}

/// The `name.attribute`, or `a.b.attribute`, that an assignment target of Python
/// gives a value (0845, 0850).
fn patched_python(walk: &mut Walk<'_>, target: Node) {
    let content = walk.content;
    let mut nodes = vec![target];
    while let Some(node) = nodes.pop() {
        // By the fields, as the target of `as` can have another kind.
        if let Some(object) = node.child_by_field_name("object")
            && let Some(attribute) = node.child_by_field_name("attribute")
        {
            if matches!(object.kind(), "identifier" | "attribute") {
                let patched = (text(object, content), text(attribute, content));
                walk.objects.patched.insert(patched);
            }
        } else if !matches!(node.kind(), "identifier" | "subscript") {
            nodes.extend(parts(node));
        }
    }
}

/// The `name.member` or `name['member']` that a script assigns, also in a
/// destructuring pattern, and a name that it assigns as `(name as T)` (0845).
fn patched_script(walk: &mut Walk<'_>, target: Node) {
    let content = walk.content;
    let mut nodes = vec![target];
    while let Some(node) = nodes.pop() {
        let node = unwrapped(node);
        let member = match node.kind() {
            "identifier" => {
                walk.objects.dropped.insert(text(node, content));
                None
            }
            "member_expression" => node
                .child_by_field_name("property")
                .map(|property| text(property, content)),
            "subscript_expression" => node
                .child_by_field_name("index")
                .and_then(|index| string_of(index, content)),
            "object_pattern" | "array_pattern" | "rest_pattern" => {
                nodes.extend(parts(node));
                None
            }
            "pair_pattern" => {
                nodes.extend(node.child_by_field_name("value"));
                None
            }
            "assignment_pattern" | "object_assignment_pattern" => {
                nodes.extend(node.child_by_field_name("left"));
                None
            }
            _ => None,
        };
        if let Some(member) = member
            && let Some(object) = node.child_by_field_name("object")
        {
            let object = unwrapped(object);
            if object.kind() == "identifier" {
                walk.objects.patched.insert((text(object, content), member));
            } else if object.kind() == "member_expression"
                && let Some(property) = object.child_by_field_name("property")
                && text(property, content) == "prototype"
                && let Some(class) = object.child_by_field_name("object")
                && class.kind() == "identifier"
            {
                let replaced = (text(class, content), member);
                walk.objects.prototyped.insert(replaced);
            }
        }
    }
}

/// Without recursion. With each node, its block and its function.
fn walk_script(walk: &mut Walk<'_>, root: Node) {
    let content = walk.content;
    let mut nodes = vec![(root, 0usize, 0usize, fields::This::Other)];
    while let Some((node, block, function, this)) = nodes.pop() {
        let at = node.start_byte();
        let mut inside = (block, function);
        for (object, member) in written_members(node, content) {
            if object.kind() == "member_expression"
                && let Some(field) = object.child_by_field_name("property")
            {
                walk.objects.deep.insert((text(field, content), member));
            }
            let object = text(object, content);
            walk.objects.members_given.insert((object, member));
        }
        let name = node.child_by_field_name("name");
        match node.kind() {
            "function_declaration"
            | "function_expression"
            | "generator_function"
            | "generator_function_declaration"
            | "arrow_function"
            | "method_definition" => {
                let declared = matches!(
                    node.kind(),
                    "function_declaration" | "generator_function_declaration"
                );
                if declared && let Some(name) = name {
                    walk.own(block, text(name, content), at);
                }
                let scope = walk.open(node, Some(block), Kind::Function);
                inside = (scope, scope);
                // The own name of a function expression holds inside it.
                if matches!(node.kind(), "function_expression" | "generator_function")
                    && let Some(name) = name
                {
                    walk.own(scope, text(name, content), at);
                }
                for field in ["parameter", "parameters"] {
                    if let Some(parameters) = node.child_by_field_name(field) {
                        let names = pattern_names(parameters, content);
                        walk.others(scope, names, at);
                    }
                }
                fields::script_parameters(walk, node, scope);
            }
            "statement_block" | "switch_body" | "for_statement" => {
                inside.0 = walk.open(node, Some(block), Kind::Block);
            }
            "catch_clause" => {
                inside.0 = walk.open(node, Some(block), Kind::Block);
                if let Some(parameter) = node.child_by_field_name("parameter") {
                    let names = pattern_names(parameter, content);
                    walk.others(inside.0, names, at);
                }
            }
            "for_in_statement" => {
                inside.0 = walk.open(node, Some(block), Kind::Block);
                if let Some(left) = node.child_by_field_name("left") {
                    let names = pattern_names(left, content);
                    match node.child_by_field_name("kind") {
                        Some(kind) if text(kind, content) == "var" => {
                            walk.others(function, names, at);
                        }
                        Some(_) => walk.others(inside.0, names, at),
                        // `for (kit.run of xs)` (0845).
                        None => {
                            walk.reassigned.extend(names);
                            patched_script(walk, left);
                        }
                    }
                }
            }
            "class" => {
                if let Some(name) = name {
                    inside.0 = walk.open(node, Some(block), Kind::Block);
                    walk.own(inside.0, text(name, content), at);
                }
            }
            "class_declaration"
            | "abstract_class_declaration"
            | "enum_declaration"
            | "internal_module"
            | "import_alias" => {
                if let Some(name) = name.or_else(|| node.named_child(0))
                    && matches!(name.kind(), "identifier" | "type_identifier")
                {
                    walk.own(block, text(name, content), at);
                }
            }
            "lexical_declaration" => declaration_script(walk, node, block, this),
            "variable_declaration" => declaration_script(walk, node, function, this),
            "import_statement" => import_script(walk, node, block),
            "assignment_expression" | "augmented_assignment_expression" => {
                if let Some(left) = node.child_by_field_name("left") {
                    let names = pattern_names(left, content);
                    walk.reassigned.extend(names);
                    patched_script(walk, left);
                }
            }
            "update_expression" => {
                if let Some(argument) = node.child_by_field_name("argument") {
                    if argument.kind() == "identifier" {
                        walk.reassigned.insert(text(argument, content));
                    }
                    patched_script(walk, argument);
                }
            }
            "call_expression" => call_on_call_script(walk, node),
            _ => {}
        }
        fields::script_node(walk, node, this, block);
        let mut cursor = node.walk();
        nodes.extend(node.named_children(&mut cursor).map(|child| {
            let this = fields::this_inside(node, child, this);
            (child, inside.0, inside.1, this)
        }));
    }
}

/// `const a = require('./a')` gives `a` the module; every other declaration
/// gives its names a value.
fn declaration_script(walk: &mut Walk<'_>, node: Node, scope: usize, this: fields::This) {
    let content = walk.content;
    for declarator in parts(node) {
        let Some(name) = declarator.child_by_field_name("name") else {
            continue;
        };
        let at = declarator.start_byte();
        let value = declarator.child_by_field_name("value");
        let module = value.and_then(|value| loaded(value, content));
        // `const a = require('./a').b` is `const { b: a } = require('./a')`.
        if name.kind() == "identifier"
            && let Some(of) = value.and_then(|value| loaded_member(value, content))
        {
            walk.member(scope, text(name, content), of, at);
            continue;
        }
        match module {
            Some(module) if name.kind() == "identifier" => {
                walk.module(scope, text(name, content), module, at, usize::MAX);
            }
            // `const { a, b: c } = require('./a')`
            Some(module) if name.kind() == "object_pattern" => {
                for property in parts(name) {
                    match taken_property(property, content) {
                        Some((member, bound)) => walk.member(scope, bound, (module, member), at),
                        None => walk.others(scope, pattern_names(property, content), at),
                    }
                }
            }
            _ => {
                // `const kit = new Kit(..)` (0845).
                if name.kind() == "identifier"
                    && let Some((class, made_at)) = value.and_then(|value| new_of(value, content))
                {
                    let made = Construction {
                        class,
                        at,
                        made_at,
                        after: 0,
                        source: Source::Made,
                        or_type: None,
                        call: None,
                        path: Chain::default(),
                    };
                    walk.objects.keep(scope, text(name, content), made);
                }
                // `const kit = make()` is what `make` returns (0907).
                if name.kind() == "identifier"
                    && declarator.child_by_field_name("type").is_none()
                    && let Some(call) = value.and_then(|value| call_of_script(value, content))
                {
                    let made = Construction {
                        class: "",
                        at,
                        made_at: at,
                        after: 0,
                        source: Source::Returned,
                        or_type: None,
                        call: Some(call),
                        path: Chain::default(),
                    };
                    walk.objects.keep(scope, text(name, content), made);
                }
                fields::script_variable(walk, declarator, scope);
                fields::script_member_value(walk, declarator, scope, this);
                let given = given(value, content);
                for name in pattern_names(name, content) {
                    walk.bind(scope, name, To::Value(given.clone()), at);
                }
            }
        }
    }
}

/// The class of `new Kit(..)` and where it stands, also in brackets, with
/// `as T`, `satisfies T` or `!`. No `await`: a `then` can give anything.
fn new_of<'c>(mut value: Node, content: &'c str) -> Option<(&'c str, usize)> {
    while matches!(
        value.kind(),
        "parenthesized_expression"
            | "as_expression"
            | "satisfies_expression"
            | "non_null_expression"
    ) {
        value = *parts(value).first()?;
    }
    if value.kind() != "new_expression" {
        return None;
    }
    let class = value.child_by_field_name("constructor")?;
    (class.kind() == "identifier").then(|| (text(class, content), value.start_byte()))
}

/// The module and the name of `require('./a').b` or `require('./a')['b']`.
fn loaded_member<'c>(value: Node, content: &'c str) -> Option<(&'c str, &'c str)> {
    let value = unwrapped(value);
    let member = match value.kind() {
        "member_expression" => text(value.child_by_field_name("property")?, content),
        "subscript_expression" => string_of(value.child_by_field_name("index")?, content)?,
        _ => return None,
    };
    let module = loaded(value.child_by_field_name("object")?, content)?;
    Some((module, member))
}

/// What the value of a declaration can be, without a look into functions. A
/// declaration without a value gets it later, perhaps from a module.
fn given<'c>(value: Option<Node>, content: &'c str) -> Given<'c> {
    let mut given = Given {
        loaded: value.is_none(),
        ..Given::default()
    };
    // With each node, whether it is an argument.
    let mut nodes: Vec<(Node, bool)> = value.into_iter().map(|value| (value, false)).collect();
    while let Some((node, argument)) = nodes.pop() {
        match node.kind() {
            "class" | "function_expression" | "generator_function" => given.own = true,
            "arrow_function" => given.own |= !argument,
            "identifier" => given.from.push(text(node, content)),
            "member_expression" | "subscript_expression" => {
                nodes.extend(node.child_by_field_name("object").map(|of| (of, argument)));
            }
            "call_expression" => {
                let Some(callee) = node.child_by_field_name("function") else {
                    continue;
                };
                let callee = unwrapped(callee);
                if matches!(text(callee, content), "require" | "import") {
                    given.loaded = true;
                    continue;
                }
                // `(function () { .. return Kit; })()`
                if matches!(callee.kind(), "function_expression" | "arrow_function") {
                    given.own = true;
                }
                if let Some(arguments) = node.child_by_field_name("arguments") {
                    nodes.extend(parts(arguments).into_iter().map(|part| (part, true)));
                }
            }
            "assignment_expression" => {
                nodes.extend(node.child_by_field_name("right").map(|of| (of, argument)));
            }
            "binary_expression"
            | "ternary_expression"
            | "sequence_expression"
            | "parenthesized_expression"
            | "as_expression"
            | "satisfies_expression"
            | "non_null_expression"
            | "await_expression" => {
                nodes.extend(parts(node).into_iter().map(|part| (part, argument)));
            }
            _ => {}
        }
    }
    given
}

fn import_script(walk: &mut Walk<'_>, node: Node, scope: usize) {
    let content = walk.content;
    let at = node.start_byte();
    // `import type * as ns` gives no value.
    let mut cursor = node.walk();
    if node.children(&mut cursor).any(|part| part.kind() == "type") {
        fields::type_statement(walk, node, scope);
        return;
    }
    let source = node
        .child_by_field_name("source")
        .and_then(|source| string_of(source, content));
    for clause in parts(node) {
        if clause.kind() == "import_require_clause"
            && let Some(name) = clause.named_child(0)
            && let Some(source) = clause.child_by_field_name("source")
            && let Some(module) = string_of(source, content)
        {
            walk.module(scope, text(name, content), module, at, usize::MAX);
        }
        if clause.kind() != "import_clause" {
            continue;
        }
        for part in parts(clause) {
            match part.kind() {
                "identifier" => {
                    let name = text(part, content);
                    match source {
                        Some(module) => walk.member(scope, name, (module, "default"), at),
                        None => walk.bind(scope, name, To::Other, at),
                    }
                }
                "namespace_import" => {
                    if let Some(name) = parts(part).first().copied()
                        && let Some(module) = source
                    {
                        walk.module(scope, text(name, content), module, at, usize::MAX);
                    }
                }
                "named_imports" => {
                    for specifier in parts(part) {
                        let Some(name) = specifier.child_by_field_name("name") else {
                            continue;
                        };
                        let bound = specifier.child_by_field_name("alias").unwrap_or(name);
                        let bound = text(bound, content);
                        let mut cursor = specifier.walk();
                        let is_type = specifier
                            .children(&mut cursor)
                            .any(|part| part.kind() == "type");
                        match source {
                            Some(module) if !is_type => {
                                walk.member(scope, bound, (module, text(name, content)), at);
                            }
                            _ => {
                                if let Some(module) = source {
                                    let of = (module, text(name, content));
                                    fields::type_import(walk, scope, bound, of, at);
                                }
                                walk.bind(scope, bound, To::Other, at);
                            }
                        }
                    }
                }
                _ => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The module of the receiver of the only `x.go` or `x.y.go` call, marked
    /// by `@`, as `module` or `module:member`.
    fn module_at(file: &str, content: &str, receiver: &str) -> Vec<String> {
        let at = content.find('@').unwrap();
        let content = content.replacen('@', "", 1);
        let mut modules: Vec<String> = read(file, &content)
            .map(|scopes| scopes.find(receiver, at))
            .unwrap_or_default()
            .into_iter()
            .map(|of| match of.member {
                Some(member) => format!("{}:{member}", of.module),
                None => of.module,
            })
            .collect();
        // Their order says nothing.
        modules.sort_unstable();
        modules
    }

    /// For each call of `run` of `content`, in the order of the file, whether
    /// something says the class of its object, by the evidence of the extractor.
    fn known(content: &str) -> Vec<bool> {
        let receivers = Receivers::new("a.py", content);
        let mut calls = crate::index::languages::extract_calls(Path::new("a.py"), content, &[])
            .unwrap_or_default();
        calls.retain(|call| call.callee_name == "run");
        calls.sort_by_key(|call| (call.at, call.evidence.len()));
        calls
            .iter()
            .map(|call| receivers.made(call, |_| true).is_some())
            .collect()
    }

    #[test]
    fn a_row_of_calls_of_python_is_followed_five_steps() {
        // Without the limit each part would ask all before it twice.
        let content = format!("from kit import Kit\nKit(){}\n", ".run()".repeat(100));
        let known = known(&content);
        assert_eq!(known.len(), 100);
        assert_eq!(known.iter().filter(|known| **known).count(), 6);
        assert!(known[..6].iter().all(|known| *known), "{known:?}");
    }

    #[test]
    fn a_row_of_calls_on_an_unknown_name_says_no_class() {
        let content = format!("def f(q):\n    q{}\n", ".run()".repeat(100));
        let known = known(&content);
        // The first is a call on the name `q`, which has no class either.
        assert_eq!(known, vec![false; 99]);
    }

    #[test]
    fn a_python_name_is_a_module_only_where_an_import_binds_it() {
        for (content, receiver, expected) in [
            ("import lib\ndef f():\n    @lib.go()\n", "lib", &["lib"][..]),
            ("def f():\n    import lib\n    @lib.go()\n", "lib", &["lib"]),
            ("from pkg import lib\n@lib.go()\n", "lib", &["pkg:lib"]),
            ("from . import lib as rel\n@rel.go()\n", "rel", &[".:lib"]),
            ("import pkg.lib\n@pkg.lib.go()\n", "pkg.lib", &["pkg.lib"]),
            ("import pkg.lib\n@pkg.go()\n", "pkg", &["pkg"]),
            ("import pkg.lib as pl\n@pl.go()\n", "pl", &["pkg.lib"]),
            (
                "try:\n    import lib\nexcept ImportError:\n    lib = None\ndef f():\n    @lib.go()\n",
                "lib",
                &["lib"],
            ),
            (
                "import lib\nclass C:\n    lib = 1\n    def f(self):\n        @lib.go()\n",
                "lib",
                &["lib"],
            ),
            ("import lib\ndef f(lib):\n    @lib.go()\n", "lib", &[]),
            (
                "import lib\ndef f():\n    @lib.go()\n    lib = make()\n",
                "lib",
                &[],
            ),
            (
                "import lib\ndef f():\n    lib = None\n    @lib.go()\n",
                "lib",
                &[],
            ),
            (
                "import lib\ndef f():\n    for lib in all():\n        @lib.go()\n",
                "lib",
                &[],
            ),
            (
                "import lib\nlib = make()\ndef f():\n    @lib.go()\n",
                "lib",
                &[],
            ),
            (
                "import lib\nlib = None\ndef f():\n    @lib.go()\n",
                "lib",
                &[],
            ),
            ("import lib\n@lib.go()\nlib = make()\n", "lib", &["lib"]),
            ("import lib\nlib = make()\n@lib.go()\n", "lib", &[]),
            ("@lib.go()\nimport lib\n", "lib", &[]),
            // The last import has the name.
            (
                "import lib\nfrom ext import lib\ndef f():\n    @lib.go()\n",
                "lib",
                &["ext:lib"],
            ),
            (
                "import lib\nimport ext.b as lib\n@lib.go()\n",
                "lib",
                &["ext.b"],
            ),
            (
                "try:\n    import a as lib\nexcept ImportError:\n    import b as lib\n\
                 def f():\n    @lib.go()\n",
                "lib",
                &["a", "b"],
            ),
            // One branch gives something else.
            (
                "if X:\n    lib = make()\nelse:\n    import lib\n@lib.go()\n",
                "lib",
                &[],
            ),
            (
                "if X:\n    lib = make()\nelse:\n    import lib\n    @lib.go()\n",
                "lib",
                &["lib"],
            ),
            (
                "if X:\n    lib = make()\nimport lib\n@lib.go()\n",
                "lib",
                &["lib"],
            ),
            (
                "lib = None\nif X:\n    import lib\n@lib.go()\n",
                "lib",
                &["lib"],
            ),
            (
                "import lib\nif X:\n    lib = make()\nif Y:\n    import lib\n@lib.go()\n",
                "lib",
                &[],
            ),
            (
                "try:\n    lib = make()\nfinally:\n    import lib\n@lib.go()\n",
                "lib",
                &["lib"],
            ),
            (
                "class A:\n    if X:\n        lib = make()\n    else:\n        import lib\n    @lib.go()\n",
                "lib",
                &[],
            ),
            (
                "import lib\nclass lib:\n    pass\ndef f():\n    @lib.go()\n",
                "lib",
                &[],
            ),
            (
                "import lib\ndef f():\n    global lib\n    lib = 1\ndef g():\n    @lib.go()\n",
                "lib",
                &[],
            ),
            // From inside a function nobody knows when, so it stays possible.
            (
                "def f():\n    global lib\n    import b as lib\nimport a as lib\ndef g():\n    @lib.go()\n",
                "lib",
                &["a", "b"],
            ),
            (
                "def f():\n    global lib\n    import b as lib\nimport a as lib\n@lib.go()\n",
                "lib",
                &["a", "b"],
            ),
            (
                "import a as lib\n@lib.go()\ndef f():\n    global lib\n    import b as lib\n",
                "lib",
                &["a"],
            ),
            (
                "def f():\n    global lib\n    lib = make()\nimport a as lib\n@lib.go()\n",
                "lib",
                &[],
            ),
            (
                "import a as lib\nwith suppress(ImportError):\n    import b as lib\ndef g():\n    @lib.go()\n",
                "lib",
                &["a", "b"],
            ),
            (
                "def g():\n    import lib\ndef f():\n    @lib.go()\n",
                "lib",
                &[],
            ),
            ("import pkg\ndef f():\n    @pkg.lib.go()\n", "pkg.lib", &[]),
        ] {
            assert_eq!(module_at("a.py", content, receiver), expected, "{content}");
        }
    }

    #[test]
    fn a_local_name_hides_an_import_and_a_class_of_the_file() {
        for (content, import, class_of_file) in [
            // A name of the whole file hides nothing.
            (
                "const lib = require('./m'), Kit = lib.Kit;\n@Kit.a();\n",
                false,
                false,
            ),
            (
                "const Kit = require('./m') || {};\n@Kit.a();\n",
                false,
                false,
            ),
            (
                "let Kit;\nfunction f() { Kit = require('./m'); @Kit.a(); }\n",
                false,
                false,
            ),
            ("class Kit {}\nfunction f() { @Kit.a(); }\n", false, false),
            ("import { Kit } from './m';\n@Kit.a();\n", false, false),
            // The class of the name is another one, inside a function.
            (
                "import { Kit } from './m';\nfunction f() { class Kit {} }\n@Kit.a();\n",
                false,
                true,
            ),
            ("function f(Kit) { @Kit.a(); }\n", true, true),
            (
                "function f() { const Kit = make(); @Kit.a(); }\n",
                true,
                true,
            ),
            (
                "function f() { const Kit = new Map(); @Kit.a(); }\n",
                true,
                true,
            ),
            (
                "function f() { const Kit = require('m'); @Kit.a(); }\n",
                false,
                true,
            ),
            (
                "function f() { let Kit; Kit = require('m'); @Kit.a(); }\n",
                false,
                true,
            ),
            (
                "function f() { const lib = require('m'), Kit = lib.Kit; @Kit.a(); }\n",
                false,
                true,
            ),
            (
                "function f(o) { const Kit = o.Kit; @Kit.a(); }\n",
                true,
                true,
            ),
            // The import of the whole file is another one than that of the function.
            (
                "const { Kit } = require('m');\nfunction f() { let Kit; Kit = g(); @Kit.a(); }\n",
                true,
                true,
            ),
            (
                "const { Kit } = require('m');\nfunction f() { const Kit = require('p'); @Kit.a(); }\n",
                true,
                true,
            ),
            ("function f() { class Kit {} @Kit.a(); }\n", true, false),
            (
                "function f() { const Kit = wrap(class {}); @Kit.a(); }\n",
                true,
                false,
            ),
            (
                "function f() { var Kit = (function () { return 1; })(); @Kit.a(); }\n",
                true,
                false,
            ),
        ] {
            let at = content.find('@').expect("a place");
            let content = content.replacen('@', "", 1);
            let scopes = read("a.js", &content).expect("scopes");
            let hidden = scopes.hidden("Kit", at);
            assert_eq!(hidden.import, import, "import: {content}");
            assert_eq!(hidden.class, class_of_file, "class: {content}");
        }
    }

    #[test]
    fn a_local_is_given_only_what_every_binding_of_it_imports() {
        for (content, expected) in [
            (
                "function f() { const { a: i } = require('./m'); @i(); }",
                &["./m:a"][..],
            ),
            (
                "function f() { const i = require('./m').a; @i(); }",
                &["./m:a"],
            ),
            ("function f() { const i = require('./m'); @i(); }", &["./m"]),
            (
                "function f() { let i = require('./m').a; i = null; @i(); }",
                &[],
            ),
            (
                "function f(c) { let i; if (c) { i = require('./m').a; } @i(); }",
                &[],
            ),
            (
                "function f(c) { const i = c ? require('./m').a : null; @i(); }",
                &[],
            ),
            (
                "function f(i) { const { i: j } = require('./m'); @i(); }",
                &[],
            ),
        ] {
            assert_eq!(module_at("a.js", content, "i"), expected, "{content}");
        }
    }

    #[test]
    fn a_script_name_is_a_module_only_where_an_import_binds_it() {
        for (content, expected) in [
            ("import * as ns from './m';\n@ns.go();\n", &["./m"][..]),
            (
                "import ns = require('./m');\nfunction f() { @ns.go(); }\n",
                &["./m"],
            ),
            ("const ns = require('./m');\n[1].map(@ns.go);\n", &["./m"]),
            (
                "function f() { const ns = require('./m'); @ns.go(); }\n",
                &["./m"],
            ),
            ("import ns from './m';\n@ns.go();\n", &["./m:default"]),
            ("import type * as ns from './m';\n@ns.go();\n", &[]),
            ("import { ns } from './m';\n@ns.go();\n", &["./m:ns"]),
            ("import { a as ns } from './m';\n@ns.go();\n", &["./m:a"]),
            ("import { type ns } from './m';\n@ns.go();\n", &[]),
            ("const { ns } = require('./m');\n@ns.go();\n", &["./m:ns"]),
            (
                "import { ns } from './m';\nfunction f(ns) { @ns.go(); }\n",
                &[],
            ),
            ("const ns = require('./m').sub;\n@ns.go();\n", &["./m:sub"]),
            (
                "const ns = require('./m')['sub'];\n@ns.go();\n",
                &["./m:sub"],
            ),
            ("const ns = require('./m').sub.more;\n@ns.go();\n", &[]),
            (
                "import * as ns from './m';\nfunction f(ns) { @ns.go(); }\n",
                &[],
            ),
            (
                "import * as ns from './m';\nfunction f({ ns }: P) { @ns.go(); }\n",
                &[],
            ),
            (
                "import * as ns from './m';\nfunction f() { const ns = make(); @ns.go(); }\n",
                &[],
            ),
            ("let ns = require('./m');\nns = other;\n@ns.go();\n", &[]),
            ("import * as ns from './m';\nclass ns {}\n@ns.go();\n", &[]),
            (
                "function g() { const ns = require('./m'); }\n@ns.go();\n",
                &[],
            ),
            (
                "import * as ns from './m';\nfunction f() { { const ns = 1; } @ns.go(); }\n",
                &["./m"],
            ),
        ] {
            assert_eq!(module_at("a.ts", content, "ns"), expected, "{content}");
        }
    }

    /// The class that `kit` surely holds at `@`, `-` for none or when
    /// `kit.run` is assigned (0845). Those of several bindings in their order.
    fn held(file: &str, content: &str) -> String {
        let at = content.find('@').unwrap();
        let content = content.replacen('@', "", 1);
        read(file, &content)
            .and_then(|scopes| {
                if scopes.objects.patched.contains(&("kit", "run")) {
                    return None;
                }
                let (_, made) = scopes.variables("kit", at)?;
                // Only a call or a field says it, which the file alone does not
                // tell.
                let elsewhere =
                    |one: &Construction| matches!(one.source, Source::Returned | Source::Member(_));
                if made.iter().any(elsewhere) {
                    return None;
                }
                let classes: Vec<&str> = made.iter().map(|one| one.class).collect();
                Some(classes.join(","))
            })
            .unwrap_or_else(|| "-".to_string())
    }

    #[test]
    fn a_variable_of_python_that_surely_holds_an_object() {
        for content in [
            "kit = Kit()\n@kit.run()\n",
            "kit: Kit = Kit(1)\n@kit.run()\n",
            "def f():\n    kit = Kit()\n    @kit.run()\n",
            "def f():\n    @kit.run()\nkit = Kit()\n",
            "kit = Kit()\ndef f():\n    def g():\n        @kit.run()\n",
            "def f():\n    kit = Kit()\n    return lambda: @kit.run()\n",
            "kit = Kit()\n[kit for kit in xs]\n@kit.run()\n",
            "if x:\n    kit = Kit()\n    @kit.run()\n",
            "class A:\n    kit = other()\n    def f(self):\n        @kit.run()\nkit = Kit()\n",
        ] {
            assert_eq!(held("a.py", content), "Kit", "{content}");
        }
    }

    #[test]
    fn a_variable_of_python_that_is_bound_in_another_way_too() {
        let top = |more: &str| format!("kit = Kit()\n{more}@kit.run()\n");
        for more in [
            "for kit in xs:\n    pass\n",
            "for a, kit in xs:\n    pass\n",
            "try:\n    pass\nexcept E as kit:\n    pass\n",
            "with open(p) as kit:\n    pass\n",
            "(kit := other())\n",
            "kit, a = x\n",
            "*kit, a = x\n",
            "kit += 1\n",
            "import kit\n",
            "import os as kit\n",
            "from m import kit\n",
            "def kit():\n    pass\n",
            "class kit:\n    pass\n",
            "match x:\n    case kit:\n        pass\n",
            "kit = 1\n",
            "del kit\n",
            "def g():\n    global kit\n",
            "kit.run = other\n",
            "kit.run, a = x\n",
            "try:\n    pass\nexcept* E as kit:\n    pass\n",
            "with ctx() as kit.run:\n    pass\n",
        ] {
            let content = top(more);
            assert_eq!(held("a.py", &content), "-", "{content}");
        }
        for content in [
            "kit = Kit()\ndef f(kit):\n    @kit.run()\n",
            "kit = Kit()\nf = lambda kit: @kit.run()\n",
            "kit = Kit()\n[@kit.run() for kit in xs]\n",
            "def f():\n    kit = Kit()\n    def g():\n        nonlocal kit\n    @kit.run()\n",
            "with Kit() as kit:\n    @kit.run()\n",
            "class A:\n    kit = Kit()\n    @kit.run()\n",
            "@kit.run()\nkit = Kit()\n",
            "kit = lib.Kit()\n@kit.run()\n",
            "kit = make().Kit()\n@kit.run()\n",
        ] {
            assert_eq!(held("a.py", content), "-", "{content}");
        }
    }

    #[test]
    fn a_variable_of_python_with_several_bindings() {
        for (content, expected) in [
            ("kit = Kit()\nkit = Kit()\n@kit.run()\n", "Kit,Kit"),
            // Which of them ran last is not asked.
            ("kit = Kit()\nkit = other()\n@kit.run()\n", "Kit,other"),
            (
                "def f():\n    kit = Kit()\n    @kit.run()\n    kit = Other()\n",
                "Kit,Other",
            ),
            (
                "def f():\n    @kit.run()\nkit = Kit()\nkit = Other()\n",
                "Kit,Other",
            ),
            // `None` says nothing.
            ("kit = Kit()\nkit = None\n@kit.run()\n", "Kit"),
            ("kit = None\nif x:\n    kit = Kit()\n@kit.run()\n", "Kit"),
            // Only the inner name of a chain has the construction.
            ("a = kit = Kit()\nkit = None\n@kit.run()\n", "Kit"),
            ("kit = a = Kit()\nkit = Kit()\n@kit.run()\n", "-"),
            // A written type is a binding with a class, also beside `= None`.
            (
                "def f(kit: Kit = None):\n    if kit is None:\n        kit = Other()\n    @kit.run()\n",
                "Kit,Other",
            ),
            (
                "kit: Kit = None\nif x:\n    kit = Other()\n@kit.run()\n",
                "Kit,Other",
            ),
            // One of them stands before the call.
            (
                "def f():\n    kit = None\n    @kit.run()\n    kit = Kit()\n",
                "-",
            ),
            ("kit = None\n@kit.run()\n", "-"),
            ("kit = None\nkit = None\n@kit.run()\n", "-"),
            ("kit = Kit()\nkit = 1\nkit = None\n@kit.run()\n", "-"),
            ("def f(kit):\n    kit = Kit()\n    @kit.run()\n", "-"),
            ("def f(kit: Kit, x=@kit.run()):\n    kit = Kit()\n", "-"),
        ] {
            assert_eq!(held("a.py", content), expected, "{content}");
        }
        let many = |count: usize| format!("{}@kit.run()\n", "kit = Kit()\n".repeat(count));
        assert_eq!(held("a.py", &many(8)), ["Kit"; 8].join(","));
        assert_eq!(held("a.py", &many(9)), "-");
        // A script keeps one binding.
        let twice = "var kit = new Kit();\nvar kit = new Kit();\n@kit.run();\n";
        assert_eq!(held("a.ts", twice), "-");
        let cleared = "let kit = new Kit();\nkit = null;\n@kit.run();\n";
        assert_eq!(held("a.ts", cleared), "-");
    }

    #[test]
    fn a_variable_of_a_script_that_surely_holds_an_object() {
        for content in [
            "const kit = new Kit();\n@kit.run();\n",
            "let kit = new Kit(1);\n@kit.run();\n",
            "var kit = new Kit;\n@kit.run();\n",
            "const kit = (new Kit());\n@kit.run();\n",
            "const kit = new Kit() as T;\n@kit.run();\n",
            "const kit = new Kit() satisfies T;\n@kit.run();\n",
            "const kit = new Kit()!;\n@kit.run();\n",
            "function f() { @kit.run(); }\nconst kit = new Kit();\n",
            "const kit = new Kit();\nfunction f() { return () => @kit.run(); }\n",
            "function f() { if (x) { var kit = new Kit(); } @kit.run(); }\n",
        ] {
            assert_eq!(held("a.ts", content), "Kit", "{content}");
        }
    }

    #[test]
    fn a_variable_of_a_script_that_is_bound_in_another_way_too() {
        let top = |more: &str| format!("let kit = new Kit();\n{more}\n@kit.run();\n");
        for more in [
            "[kit] = x;",
            "({ kit } = x);",
            "({ a: kit } = x);",
            "for (kit of xs) {}",
            "kit ||= x;",
            "kit++;",
            "kit = other;",
            "function g() { kit = other; }",
            "const h = () => { kit = other; };",
            "function kit() {}",
            "var kit = x;",
            "kit.run = other;",
            "kit['run'] = other;",
            "({ run: kit.run } = obj);",
            "[kit.run] = xs;",
            "[a, ...kit.run] = xs;",
            "for (kit.run of xs) {}",
        ] {
            let content = top(more);
            assert_eq!(held("a.ts", &content), "-", "{content}");
        }
        for content in [
            "const kit = new Kit();\nfunction f(kit) { @kit.run(); }\n",
            "const kit = new Kit();\nconst f = kit => @kit.run();\n",
            "const kit = new Kit();\n{ const { kit } = x; @kit.run(); }\n",
            "const kit = new Kit();\ntry {} catch (kit) { @kit.run(); }\n",
            "const kit = new Kit();\nfor (const kit of xs) { @kit.run(); }\n",
            "const kit = new Kit();\nfor (const kit in xs) { @kit.run(); }\n",
            "@kit.run();\nconst kit = new Kit();\n",
            "const kit = await new Kit();\n@kit.run();\n",
            "const kit = new ns.Kit();\n@kit.run();\n",
            "const kit = make(new Kit());\n@kit.run();\n",
            "{ const kit = new Kit(); }\n@kit.run();\n",
        ] {
            assert_eq!(held("a.ts", content), "-", "{content}");
        }
    }

    /// A default value and the names of a comprehension in a class body (0845).
    #[test]
    fn code_that_runs_in_a_class_body_of_python() {
        let top = "kit = Kit()\nclass C:\n    kit = Other()\n";
        for (code, expected) in [
            ("    def f(self, x=@kit.run()):\n        pass\n", "-"),
            ("    def f(self) -> @kit.run():\n        pass\n", "-"),
            ("    f = lambda x=@kit.run(): x\n", "-"),
            ("    xs = [x for x in @kit.run()]\n", "-"),
            ("    def f(self):\n        @kit.run()\n", "Kit"),
            ("    f = lambda: @kit.run()\n", "Kit"),
        ] {
            assert_eq!(held("a.py", &format!("{top}{code}")), expected, "{code}");
        }
        // Where the class body has no such name, and the object is made before.
        let plain = "class C:\n    def f(self, x=@kit.run()):\n        pass\n";
        assert_eq!(held("a.py", &format!("kit = Kit()\n{plain}")), "Kit");
        assert_eq!(held("a.py", &format!("{plain}kit = Kit()\n")), "-");
        let local = "class Kit:\n    pass\nclass C:\n    Kit = other\n";
        assert!(!own_class(&format!(
            "{local}    def f(x=@Kit()):\n        pass\n"
        )));
        assert!(own_class(&format!(
            "{local}    def f(x):\n        @Kit()\n"
        )));
    }

    /// Whether `Kit` at `@` is surely a class that the file declares (0845).
    fn own_class(content: &str) -> bool {
        let at = content.find('@').unwrap();
        let content = content.replacen('@', "", 1);
        read("a.py", &content).is_some_and(|scopes| {
            scopes
                .class_at("Kit", at)
                .is_some_and(|(own, _)| own.is_some())
        })
    }

    #[test]
    fn a_python_class_whose_name_the_module_binds_again() {
        let class = "class Kit:\n    pass\n";
        assert!(own_class(&format!("{class}@Kit()\n")));
        for more in [
            "(Kit := make())\n",
            "try:\n    pass\nexcept E as Kit:\n    pass\n",
        ] {
            let content = format!("{class}{more}@Kit()\n");
            assert!(!own_class(&content), "{content}");
        }
    }
}
