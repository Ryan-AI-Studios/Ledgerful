//! A call through the name of a module, `lib.work()` (0803).
//!
//! `call_graph::Receivers` says which module the name in front of the function
//! is where the call stands. Here the module is found among the indexed files
//! and the function in what that file gives out, see `module_exports`. Only a
//! sure target is an answer. In doubt there is none and the call is resolved as
//! any other.

use super::class_order::{Node, order_of};
use super::imports::{Imports, function_of_module, functions};
use super::{
    Family, FileFacts, ResolveCandidate, ResolveInput, ResolveResult, ambiguous, is_default_export,
    resolved, unresolved,
};
use crate::index::call_graph::{
    CallEdge, CallKind, ITSELF_EVIDENCE, InitMark, OWN_EVIDENCE, VALUE_EVIDENCE, init_mark,
    made_mark, this_mark,
};
use crate::index::module_exports::{
    CTOR_OF_ENUM, GIVEN, GIVEN_ABOVE, GIVEN_BASES, GIVEN_CTOR, GIVEN_FIELD, GIVEN_FIELD_AS,
    GIVEN_ITSELF, GIVEN_MADE, GIVEN_MEMBER, GIVEN_NAME, GIVEN_OBJECT, GIVEN_RETURN, GIVEN_SEVERAL,
    GIVEN_STAR, GIVEN_TYPE, GIVEN_VALUE,
};
use std::collections::{HashMap, HashSet};

/// How many files are followed behind one name.
const MAX_DEPTH: usize = 8;
/// So many classes are asked above one.
const MAX_ABOVE: usize = 16;

/// A module as the import of a file writes it: `a.b` of `import a.b` or
/// `./a` of a script, and for `from pkg import lib` the module `pkg` with the
/// member `lib`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ModuleRef {
    pub(crate) module: String,
    pub(crate) member: Option<String>,
}

/// A method that is called on an object (0845) or on a class (0850), with what
/// the scopes of the file say of the class.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Made {
    pub(crate) method: String,
    /// The class, when the calling file declares it.
    pub(crate) own: Option<String>,
    /// The class of the calling file above `own` that has the method when `own`
    /// does not.
    pub(crate) above: Option<String>,
    /// The imports that the class can be; with `own`, those of the imported
    /// class above it.
    pub(crate) from: Vec<ModuleRef>,
    /// The class comes from a written type, so an interface is followed too
    /// (0847).
    pub(crate) typed: bool,
    /// `from` are modules, and this is the class that they give (0850).
    pub(crate) within: Option<String>,
    /// The call is on the class itself, not on an object of it (0850).
    pub(crate) on_class: bool,
    /// Only the classes `from` themselves are asked, not those above them: a
    /// class of Python has others beside them (0898).
    pub(crate) only: bool,
    /// What to try when this gives no method: the written type behind the call
    /// of a function (0847).
    pub(crate) otherwise: Option<Box<Made>>,
    /// The class is what a call returns (0903). `own`, `from` and `above` are
    /// empty then.
    pub(crate) returned: Option<Box<Returned>>,
    /// The object has several bindings, and this is what each says (0905). All
    /// have to mean the same method. Nothing else is read then.
    pub(crate) all: Vec<Made>,
    /// The object is what fields hold of an object of the class, interface or
    /// type that `own` or `from` name (0912).
    pub(crate) field: Option<Box<OfField>>,
    /// The calling file gives the receiver the method by `setattr`, which only
    /// the rule for an object of another module asks (0911).
    pub(crate) given: bool,
}

/// Fields behind one another of a type of TypeScript (0912).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OfField {
    pub(crate) path: Vec<String>,
    /// The names whose method of the call the calling file gives another value.
    pub(crate) replaced: Vec<String>,
}

impl Made {
    /// `method` of a class that the imports `from` can be, and nothing else.
    pub(crate) fn of(method: &str, from: Vec<ModuleRef>) -> Self {
        Self {
            method: method.to_string(),
            own: None,
            above: None,
            from,
            typed: false,
            within: None,
            on_class: false,
            only: false,
            otherwise: None,
            returned: None,
            all: Vec::new(),
            field: None,
            given: false,
        }
    }
}

/// A call of Python or of TypeScript (0907), of whose return type a method is
/// asked (0903).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Returned {
    /// An `async def` gives its type only with `await`.
    pub(crate) awaited: bool,
    /// The function by its name, also behind a module.
    pub(crate) function: Option<Called>,
    /// Else the call of a method on an object or a class.
    pub(crate) method: Option<Box<Made>>,
    /// That object asked for the method of the outer call, for `Self`.
    pub(crate) object: Option<Box<Made>>,
    /// The names whose method of the outer call the file gives another value.
    pub(crate) replaced: Vec<String>,
}

/// A function as the calling file names it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Called {
    pub(crate) name: String,
    /// The imports of the name, or of the module in front of it. Empty for a
    /// function of the file or of a star import.
    pub(crate) from: Vec<ModuleRef>,
    /// `from` are modules, as `lib` of `lib.make()`.
    pub(crate) through: bool,
}

/// The type that a field of a script is declared with (0912).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Type<'n> {
    /// A class or interface that the file declares.
    Local(&'n str),
    /// An object type of the file: it has fields and no method.
    Shape(&'n str),
    /// What the file gives out under this name.
    Given(&'n str),
}

/// What a file says of the type of a name or of a field (0912).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Typed<'n> {
    Nothing,
    One(i64, Type<'n>),
    /// Declared, but not surely one class.
    Doubt,
}

impl Typed<'_> {
    fn and(self, other: Self) -> Self {
        match (self, other) {
            (Self::Nothing, typed) | (typed, Self::Nothing) => typed,
            (a, b) if a == b => a,
            _ => Self::Doubt,
        }
    }
}

/// What a module says of a name.
#[derive(Clone, Copy)]
enum Answer<'a> {
    Nothing,
    One(&'a ResolveCandidate),
    /// Two functions, or a value that nothing tells.
    Doubt,
}

impl Answer<'_> {
    fn and(self, other: Self) -> Self {
        match (self, other) {
            (Self::Nothing, answer) | (answer, Self::Nothing) => answer,
            (Self::One(a), Self::One(b)) if a.symbol_id == b.symbol_id => Self::One(a),
            _ => Self::Doubt,
        }
    }
}

/// Which class a name is, for the order of Python (0906).
enum Found {
    /// The module does not have the name.
    Nothing,
    One(Node),
    /// Not surely one class.
    Doubt,
}

impl Found {
    fn and(self, other: Self) -> Self {
        match (self, other) {
            (Self::Nothing, found) | (found, Self::Nothing) => found,
            (Self::One(a), Self::One(b)) if a == b => Self::One(a),
            _ => Self::Doubt,
        }
    }
}

struct Search<'s, 'a> {
    input: &'s ResolveInput<'a>,
    imports: Imports<'a>,
    python: bool,
    /// The names of files that were asked, so that a cycle ends.
    asked: HashSet<(i64, String)>,
    /// Whether [`Self::method_of`] has found the class, with the method or not,
    /// or was led out of the project (0818).
    settled: bool,
    /// Whether a class was found that surely does not declare the method itself:
    /// one above it can have it (0850).
    lacks: bool,
    /// Whether a class gives the name itself another value, so that no other
    /// method of the name is meant (0900).
    held: bool,
    /// The method is a constructor: only a class that surely declares it has it
    /// (0822).
    constructs: bool,
    /// Then a class that surely declares none is the answer itself (0899). Not
    /// for `super(..)`, which makes no object of the class above.
    itself: bool,
    /// Python calls the class, which is not `super()`: also a `__new__` and the
    /// `__init__` of a decorated class are run (0902).
    called: bool,
    /// The class comes from a written type, which can name an interface (0847).
    written: bool,
    /// The method is called on an object: not where the name can be a value
    /// (0845).
    object: bool,
    /// Where the method of a class is asked for, what `X.name = Y` gave that
    /// name is taken instead (0846). With whether the call makes an object.
    member: Option<bool>,
    /// How many classes above one may still be asked for the method that it
    /// lacks (0898). 0: only the class itself is asked.
    climbs: usize,
    /// The name can be an object that its module holds (0911): a value of it
    /// is then read by its `#val:` row. Only for the name that a call is on.
    instance: bool,
    /// An object was read, so the answer is from its class.
    valued: bool,
}

/// The module `member` below the Python module `module`.
fn submodule(module: &str, member: &str) -> String {
    if module.ends_with('.') {
        format!("{module}{member}")
    } else {
        format!("{module}.{member}")
    }
}

impl<'s, 'a> Search<'s, 'a> {
    /// A search for a Python file; `None` for a caller in another language.
    fn python(input: &'s ResolveInput<'a>) -> Option<Self> {
        Self::of(input).filter(|search| search.python)
    }

    /// A search for a Python file or a script.
    fn of(input: &'s ResolveInput<'a>) -> Option<Self> {
        let python = match input.family(input.caller_file_id)? {
            Family::Python => true,
            Family::Script => false,
            _ => return None,
        };
        Some(Self {
            input,
            imports: input.imports?,
            python,
            asked: HashSet::new(),
            settled: false,
            lacks: false,
            held: false,
            constructs: false,
            itself: true,
            called: false,
            written: false,
            object: false,
            member: None,
            climbs: 0,
            instance: false,
            valued: false,
        })
    }

    fn row(&self, file_id: i64, key: &str) -> Option<&'a str> {
        let bindings: &'a super::FileBindings = self.imports.bindings;
        Some(bindings.get(&file_id)?.get(key)?.source_path.as_str())
    }

    fn file_of(&self, from: i64, module: &str) -> Option<i64> {
        if self.python {
            self.imports.index.python_module(from, module)
        } else {
            self.imports.index.script_module(from, module)
        }
    }

    /// The file that `of`, as written in the file `from`, is.
    fn module(&self, from: i64, of: &ModuleRef, depth: usize) -> Option<i64> {
        let Some(member) = of.member.as_deref() else {
            return self.file_of(from, &of.module);
        };
        if depth > MAX_DEPTH {
            return None;
        }
        // `from pkg import lib` takes what `pkg` has as `lib` first.
        if let Some(package) = self.file_of(from, &of.module)
            && let Some(rows) = self.row(package, &format!("{GIVEN_NAME}{member}"))
        {
            return self.one_module(package, member, rows, depth);
        }
        self.python
            .then(|| self.file_of(from, &submodule(&of.module, member)))
            .flatten()
    }

    /// The one module that all `rows` of the name `name` of `file_id` are.
    fn one_module(&self, file_id: i64, name: &str, rows: &str, depth: usize) -> Option<i64> {
        let mut found = None;
        for row in rows.lines() {
            let parts: Vec<&str> = row.split('\t').collect();
            let file = match parts.as_slice() {
                ["mod", module] => self.file_of(file_id, module)?,
                // `from . import lib` in the package itself.
                ["from", module, member]
                    if *member == name && self.file_of(file_id, module) == Some(file_id) =>
                {
                    self.file_of(file_id, &submodule(module, member))?
                }
                ["from", module, member] => {
                    let of = ModuleRef {
                        module: (*module).to_string(),
                        member: Some((*member).to_string()),
                    };
                    self.module(file_id, &of, depth + 1)?
                }
                _ => return None,
            };
            if found.is_some_and(|other| other != file) {
                return None;
            }
            found = Some(file);
        }
        found
    }

    /// The function `name` of the file `file_id`, as another file gets it.
    fn name(&mut self, file_id: i64, name: &str, depth: usize) -> Answer<'a> {
        if depth > MAX_DEPTH
            || self.row(file_id, GIVEN).is_none()
            || !self.asked.insert((file_id, name.to_string()))
        {
            return Answer::Nothing;
        }
        let Some(rows) = self.row(file_id, &format!("{GIVEN_NAME}{name}")) else {
            return self.starred(file_id, name, depth);
        };
        // A function that the file declares, and what it takes from elsewhere.
        // That of the file is the answer of Python's `try: from fast import f`
        // with an own `def f`.
        let mut own = Answer::Nothing;
        let mut taken = Answer::Nothing;
        for row in rows.lines() {
            let parts: Vec<&str> = row.split('\t').collect();
            match parts.as_slice() {
                ["def", local] => own = own.and(self.declared(file_id, local)),
                ["from", module, member] => {
                    if let Some(file) = self.file_of(file_id, module) {
                        taken = taken.and(self.name(file, member, depth + 1));
                    }
                }
                // `f = m.f` of an imported `m`.
                ["attr", holder, member] => {
                    let module = self
                        .row(file_id, &format!("{GIVEN_NAME}{holder}"))
                        .and_then(|rows| self.one_module(file_id, holder, rows, depth));
                    let answer = match module {
                        Some(file) => self.name(file, member, depth + 1),
                        None => Answer::Doubt,
                    };
                    taken = taken.and(answer);
                }
                ["same", other] => taken = taken.and(self.name(file_id, other, depth + 1)),
                // A module or a namespace is no function.
                ["mod" | "space", _] => {}
                _ => own = Answer::Doubt,
            }
        }
        match (own, taken) {
            (Answer::Doubt, _) | (_, Answer::Doubt) => Answer::Doubt,
            (Answer::Nothing, taken) => taken,
            (own, taken) if !self.python => own.and(taken),
            (own, _) => own,
        }
    }

    /// The function that the calling file names as `called` says (0903).
    fn function(&mut self, called: &Called) -> Answer<'a> {
        let caller = self.input.caller_file_id;
        if called.from.is_empty() {
            // A script need not export what it declares, so has no row for it.
            return if self.python {
                self.name(caller, &called.name, 0)
            } else {
                self.declared(caller, &called.name)
            };
        }
        let mut answer = Answer::Nothing;
        for of in &called.from {
            self.asked.clear();
            let found = if called.through {
                self.module(caller, of, 0)
                    .map(|file| (file, called.name.as_str()))
            } else {
                // A module as a whole is no function.
                of.member
                    .as_deref()
                    .and_then(|member| Some((self.file_of(caller, &of.module)?, member)))
            };
            if let Some((file, name)) = found {
                self.asked.clear();
                answer = answer.and(self.name(file, name, 0));
            }
        }
        answer
    }

    /// The function `name` behind the star imports of `file_id`.
    fn starred(&mut self, file_id: i64, name: &str, depth: usize) -> Answer<'a> {
        // `*` of Python leaves out private names, that of a script `default`.
        if (self.python && name.starts_with('_')) || (!self.python && name == "default") {
            return Answer::Nothing;
        }
        let mut answer = Answer::Nothing;
        if let Some(modules) = self.row(file_id, GIVEN_STAR) {
            for module in modules.lines() {
                if let Some(file) = self.file_of(file_id, module) {
                    answer = answer.and(self.name(file, name, depth + 1));
                }
            }
        }
        answer
    }

    /// The method `method` of the class or function that `of`, as written in the
    /// script `from`, is (0818).
    fn method_of(&mut self, from: i64, of: &ModuleRef, method: &str) -> Answer<'a> {
        let Some(file) = self.file_of(from, &of.module) else {
            self.settled = true;
            return Answer::Nothing;
        };
        match of.member.as_deref() {
            Some(member) => self.method_given(file, member, method, 0),
            None => self.method_of_itself(file, method),
        }
    }

    /// The same for what `file_id` gives out as `name`.
    fn method_given(&mut self, file_id: i64, name: &str, method: &str, depth: usize) -> Answer<'a> {
        if depth > MAX_DEPTH || !self.asked.insert((file_id, name.to_string())) {
            return Answer::Nothing;
        }
        let mut answer = Answer::Nothing;
        // What is a type only has a row of its own. A written type means it
        // also where a value has the name.
        if self.written
            && let Some(line) = self.row(file_id, &format!("{GIVEN_TYPE}{name}"))
        {
            return match line.split('\t').collect::<Vec<_>>().as_slice() {
                ["from", module, member] => match self.file_of(file_id, module) {
                    Some(file) => self.method_given(file, member, method, depth + 1),
                    None => self.outside(),
                },
                _ => self.method_in(file_id, line, method),
            };
        }
        let Some(rows) = self.row(file_id, &format!("{GIVEN_NAME}{name}")) else {
            if name == "default" {
                return self.method_of_itself(file_id, method);
            }
            // `*` of Python leaves out private names.
            if self.python && name.starts_with('_') {
                return answer;
            }
            for module in self
                .row(file_id, GIVEN_STAR)
                .into_iter()
                .flat_map(str::lines)
            {
                match self.file_of(file_id, module) {
                    Some(file) => {
                        answer = answer.and(self.method_given(file, name, method, depth + 1));
                    }
                    None => self.settled = true,
                }
            }
            return answer;
        };
        for row in rows.lines() {
            let parts: Vec<&str> = row.split('\t').collect();
            let next = match parts.as_slice() {
                ["def" | "class", owner] => self.method_in(file_id, owner, method),
                // A namespace gives the functions that it exports (0900). It
                // is no class and no object.
                ["space", owner] if !self.constructs && !self.object => {
                    let constructs = self.member == Some(true);
                    self.member_in(file_id, owner, method, constructs)
                }
                ["space", _] => Answer::Nothing,
                ["from", module, member] => match self.file_of(file_id, module) {
                    Some(file) => self.method_given(file, member, method, depth + 1),
                    None => self.outside(),
                },
                ["mod", module] => match self.file_of(file_id, module) {
                    Some(file) => self.method_of_itself(file, method),
                    None => self.outside(),
                },
                ["other"] if self.instance => self.object_value(file_id, name, method),
                _ => Answer::Doubt,
            };
            answer = answer.and(next);
        }
        answer
    }

    fn outside(&mut self) -> Answer<'a> {
        self.settled = true;
        Answer::Doubt
    }

    /// The same for the class or function that the module `file_id` is.
    fn method_of_itself(&mut self, file_id: i64, method: &str) -> Answer<'a> {
        let line = self.row(file_id, GIVEN_ITSELF).unwrap_or_default();
        match line.split('\t').collect::<Vec<_>>().as_slice() {
            ["def" | "class", owner] => self.method_in(file_id, owner, method),
            _ => Answer::Nothing,
        }
    }

    /// The method `owner.method` of the file `file_id`, or that of a class above
    /// `owner`.
    fn method_in(&mut self, file_id: i64, owner: &str, method: &str) -> Answer<'a> {
        let lacked = self.lacks;
        let own = self.method_of_class(file_id, owner, method);
        if self.climbs == 0
            || self.constructs
            || self.member.is_some()
            || !matches!(own, Answer::Nothing)
        {
            return own;
        }
        // A value of the name in this class hides what is above it, also for
        // `self.name()` (0908).
        let values = self.row(file_id, &format!("{GIVEN_OBJECT}{owner}"));
        if values.is_some_and(|values| values.lines().any(|value| value == method)) {
            return Answer::Doubt;
        }
        // What a class above has is asked for an object, by the same rules.
        let object = std::mem::replace(&mut self.object, true);
        self.climbs -= 1;
        let above = self.method_above(file_id, owner, method);
        self.object = object;
        if !matches!(above, Answer::Nothing) {
            self.lacks = lacked;
        }
        above
    }

    /// The method that the class `owner` of the file `file_id` has from above
    /// (0898).
    fn method_above(&mut self, file_id: i64, owner: &str, method: &str) -> Answer<'a> {
        // A private name is of its own class only.
        if self.climbs == 0
            || method.starts_with('#')
            || (self.python && method.starts_with("__") && !method.ends_with("__"))
        {
            return Answer::Doubt;
        }
        let Some(row) = self.row(file_id, &format!("{GIVEN_ABOVE}{owner}")) else {
            return Answer::Nothing;
        };
        for line in row.lines() {
            let parts: Vec<&str> = line.split('\t').collect();
            let answer = match parts.as_slice() {
                ["holds", names @ ..] if names.contains(&method) => {
                    self.held = true;
                    Answer::Doubt
                }
                ["holds", ..] => Answer::Nothing,
                // The lines of Python name all classes of the file in their order.
                ["class", name] if self.python => self.method_of_class(file_id, name, method),
                ["class" | "def", name] => return self.method_in(file_id, name, method),
                ["base", name] => {
                    if self
                        .row(file_id, &format!("{GIVEN_SEVERAL}{name}"))
                        .is_some()
                    {
                        self.climbs = 0;
                    }
                    return self.method_given(file_id, name, method, 0);
                }
                ["from", module, member] => {
                    return match self.file_of(file_id, module) {
                        Some(file) => self.method_given(file, member, method, 0),
                        None => self.outside(),
                    };
                }
                ["mod", module] => {
                    return match self.file_of(file_id, module) {
                        Some(file) => self.method_of_itself(file, method),
                        None => self.outside(),
                    };
                }
                _ => Answer::Doubt,
            };
            if !matches!(answer, Answer::Nothing) {
                return answer;
            }
        }
        Answer::Nothing
    }

    /// The method `method` that the class `owner` of the file `file_id` itself
    /// declares.
    fn method_of_class(&mut self, file_id: i64, owner: &str, method: &str) -> Answer<'a> {
        self.settled = true;
        // Only a class without that method has a row, so none is passed by.
        if let Some(constructs) = self.member {
            return self.member_in(file_id, owner, method, constructs);
        }
        let mut run = method;
        if self.constructs {
            match self.row(file_id, &format!("{GIVEN_CTOR}{owner}")) {
                Some("") => {}
                Some(CTOR_OF_ENUM) if !self.called => {}
                Some(line) if self.called && line != CTOR_OF_ENUM => run = line,
                _ => {
                    let sure =
                        self.itself && self.row(file_id, &format!("{GIVEN_MADE}{owner}")).is_some();
                    return sure
                        .then(|| class_of(self.input, file_id, owner))
                        .flatten()
                        .map_or(Answer::Doubt, Answer::One);
                }
            }
        }
        if self.object {
            // Python needs the row, a script has one only for what to leave out.
            match self.row(file_id, &format!("{GIVEN_OBJECT}{owner}")) {
                Some(values) if values.lines().any(|value| value == method) => {
                    return Answer::Doubt;
                }
                None if self.python => return Answer::Doubt,
                _ => {}
            }
        }
        let input: &ResolveInput<'a> = self.input;
        let named = input.candidates_by_qualified.get(&format!("{owner}.{run}"));
        let mut found = named.map(|all| input.callable(all)).unwrap_or_default();
        found.retain(|c| c.file_id == file_id);
        match found.as_slice() {
            [] => {
                self.lacks = true;
                Answer::Nothing
            }
            [one] => Answer::One(one),
            _ => Answer::Doubt,
        }
    }

    /// The file that declares the type that `file_id` gives out as `name`, with
    /// its name there (0912). `asked` ends a cycle.
    fn declared_type<'n>(
        &self,
        file_id: i64,
        name: &'n str,
        depth: usize,
        asked: &mut HashSet<(i64, String)>,
    ) -> Typed<'n>
    where
        'a: 'n,
    {
        if depth > MAX_DEPTH {
            return Typed::Doubt;
        }
        if !asked.insert((file_id, name.to_string())) {
            return Typed::Nothing;
        }
        let here = |local: &'n str| Typed::One(file_id, Type::Local(local));
        if let Some(line) = self.row(file_id, &format!("{GIVEN_TYPE}{name}")) {
            return match line.split('\t').collect::<Vec<_>>().as_slice() {
                ["from", module, member] => match self.file_of(file_id, module) {
                    Some(file) => self.declared_type(file, member, depth + 1, asked),
                    None => Typed::Doubt,
                },
                _ => here(line),
            };
        }
        if let Some(local) = self.row(file_id, &format!("{GIVEN_FIELD_AS}{name}")) {
            return here(local);
        }
        let rows = self.row(file_id, &format!("{GIVEN_NAME}{name}"));
        let mut passed = Typed::Nothing;
        let mut class = None;
        for row in rows.into_iter().flat_map(str::lines) {
            match row.split('\t').collect::<Vec<_>>().as_slice() {
                ["from", module, member] => {
                    passed = passed.and(match self.file_of(file_id, module) {
                        Some(file) => self.declared_type(file, member, depth + 1, asked),
                        None => Typed::Doubt,
                    });
                }
                ["class", owner] => class = Some(*owner),
                _ => {}
            }
        }
        if passed != Typed::Nothing {
            return passed;
        }
        if let Some(owner) = class {
            return here(owner);
        }
        let Some(stars) = self.row(file_id, GIVEN_STAR) else {
            if name == "default" {
                let line = self.row(file_id, GIVEN_ITSELF).unwrap_or_default();
                return match line.split_once('\t') {
                    Some(("class", owner)) => here(owner),
                    _ => Typed::Nothing,
                };
            }
            let row = self.row(file_id, &format!("{GIVEN_FIELD}{name}"));
            return row.map_or(Typed::Nothing, |_| here(name));
        };
        // In a file with stars, what it declares itself has a row of its own.
        for module in stars.lines() {
            if let Some(file) = self.file_of(file_id, module) {
                passed = passed.and(self.declared_type(file, name, depth + 1, asked));
            }
        }
        passed
    }

    /// The type of the field `field` of the type `local` of the file `file_id`,
    /// else of what that extends (0912).
    fn field_type<'n>(
        &self,
        file_id: i64,
        local: &'n str,
        field: &str,
        depth: usize,
        asked: &mut HashSet<(i64, String)>,
    ) -> Typed<'n>
    where
        'a: 'n,
    {
        if depth > MAX_ABOVE {
            return Typed::Doubt;
        }
        if !asked.insert((file_id, local.to_string())) {
            return Typed::Nothing;
        }
        let Some(row) = self.row(file_id, &format!("{GIVEN_FIELD}{local}")) else {
            return Typed::Nothing;
        };
        let mut bases = Vec::new();
        for line in row.lines() {
            let parts: Vec<&'a str> = line.split('\t').collect();
            match parts.as_slice() {
                ["^", base @ ..] => bases.push(base.to_vec()),
                [name, kind @ ..] if *name == field => {
                    return match kind {
                        ["class", class] => Typed::One(file_id, Type::Local(class)),
                        ["shape", shape] => Typed::One(file_id, Type::Shape(shape)),
                        ["from", module, member] => match self.file_of(file_id, module) {
                            Some(file) => Typed::One(file, Type::Given(member)),
                            None => Typed::Doubt,
                        },
                        _ => Typed::Doubt,
                    };
                }
                _ => {}
            }
        }
        let mut found = Typed::Nothing;
        for base in bases {
            let (file, name) = match base.as_slice() {
                ["class" | "shape", name] => (file_id, *name),
                ["from", module, member] => {
                    let Some(file) = self.file_of(file_id, module) else {
                        return Typed::Doubt;
                    };
                    match self.declared_type(file, member, 0, &mut HashSet::new()) {
                        Typed::One(file, Type::Local(name)) => (file, name),
                        // A base without a field of its own has no row.
                        Typed::Nothing => continue,
                        _ => return Typed::Doubt,
                    }
                }
                _ => return Typed::Doubt,
            };
            found = found.and(self.field_type(file, name, field, depth + 1, asked));
        }
        found
    }

    /// The type that the fields `path` hold of an object of the type `typed` of
    /// the file `file_id` (0912).
    fn behind_fields<'n>(
        &self,
        file_id: i64,
        typed: Type<'n>,
        path: &[String],
    ) -> Option<(i64, Type<'n>)>
    where
        'a: 'n,
    {
        let (mut file, mut typed) = (file_id, typed);
        for field in path {
            let (at, local) = match typed {
                Type::Local(local) | Type::Shape(local) => (file, local),
                Type::Given(name) => match self.declared_type(file, name, 0, &mut HashSet::new()) {
                    Typed::One(at, Type::Local(local)) => (at, local),
                    _ => return None,
                },
            };
            let Typed::One(next, held) = self.field_type(at, local, field, 0, &mut HashSet::new())
            else {
                return None;
            };
            (file, typed) = (next, held);
        }
        Some((file, typed))
    }

    /// The class that the file `file_id` gives another one as `name` (0906).
    /// `asked` ends a cycle of imports.
    fn class_given(
        &self,
        file_id: i64,
        name: &str,
        depth: usize,
        asked: &mut HashSet<(i64, String)>,
    ) -> Found {
        if depth > MAX_DEPTH || self.row(file_id, GIVEN).is_none() {
            return Found::Doubt;
        }
        let mut found = Found::Nothing;
        if !asked.insert((file_id, name.to_string())) {
            return found;
        }
        let Some(rows) = self.row(file_id, &format!("{GIVEN_NAME}{name}")) else {
            // `*` leaves out private names.
            if name.starts_with('_') {
                return found;
            }
            for module in self
                .row(file_id, GIVEN_STAR)
                .into_iter()
                .flat_map(str::lines)
            {
                // A module that is not here can give the name too.
                found = found.and(match self.file_of(file_id, module) {
                    Some(file) => self.class_given(file, name, depth + 1, asked),
                    None => Found::Doubt,
                });
            }
            return found;
        };
        for row in rows.lines() {
            let next = match row.split('\t').collect::<Vec<_>>().as_slice() {
                ["class", owner] => Found::One(Node::Class(file_id, (*owner).to_string())),
                ["from", module, member] => match self.file_of(file_id, module) {
                    Some(file) => match self.class_given(file, member, depth + 1, asked) {
                        Found::Nothing => Found::Doubt,
                        given => given,
                    },
                    None => self.class_outside(module, member),
                },
                _ => Found::Doubt,
            };
            found = found.and(next);
        }
        found
    }

    /// The class `name` of the module `module` that no file of the project is.
    fn class_outside(&self, module: &str, name: &str) -> Found {
        if self.imports.index.python_outside(module) {
            Found::One(Node::Outside(format!("{module}\t{name}")))
        } else {
            Found::Doubt
        }
    }

    /// The class `lib.Base` that the file `file_id` writes as a base, `lib`
    /// being a module that it imports (0906).
    fn class_through(&self, file_id: i64, path: &str) -> Found {
        let Some((holder, name)) = path.split_once('.') else {
            return Found::Doubt;
        };
        let Some(rows) = self.row(file_id, &format!("{GIVEN_NAME}{holder}")) else {
            return Found::Doubt;
        };
        let mut found = Found::Nothing;
        for row in rows.lines() {
            let (module, member) = match row.split('\t').collect::<Vec<_>>().as_slice() {
                ["mod", module] => (*module, None),
                ["from", module, member] => (*module, Some(*member)),
                _ => return Found::Doubt,
            };
            let of = ModuleRef {
                module: module.to_string(),
                member: member.map(str::to_string),
            };
            let next = match self.module(file_id, &of, 0) {
                Some(file) => match self.class_given(file, name, 0, &mut HashSet::new()) {
                    Found::Nothing => Found::Doubt,
                    given => given,
                },
                None => {
                    let module = member
                        .map_or_else(|| module.to_string(), |member| submodule(module, member));
                    self.class_outside(&module, name)
                }
            };
            found = found.and(next);
        }
        found
    }

    /// The bases of the class `name` of the file `file_id` in their written
    /// order (0906); `None` when one of them is not sure. `closed` is set for a
    /// class that answers a lookup in its own way.
    fn bases_of(&self, file_id: i64, name: &str, closed: &mut bool) -> Option<Vec<Node>> {
        let Some(row) = self.row(file_id, &format!("{GIVEN_BASES}{name}")) else {
            // Without that row only a class with one for objects has no bases.
            let object = self.row(file_id, &format!("{GIVEN_OBJECT}{name}"));
            return object.map(|_| Vec::new());
        };
        let mut bases = Vec::new();
        for line in row.lines() {
            if line == "closed" {
                *closed = true;
                continue;
            }
            let Found::One(base) = self.base_of(file_id, line) else {
                return None;
            };
            bases.push(base);
        }
        Some(bases)
    }

    /// The class that the line `line` of a row of bases of the file `file_id`
    /// means.
    fn base_of(&self, file_id: i64, line: &str) -> Found {
        match line.split('\t').collect::<Vec<_>>().as_slice() {
            ["class", name] => Found::One(Node::Class(file_id, (*name).to_string())),
            ["base", name] => self.class_given(file_id, name, 0, &mut HashSet::new()),
            ["through", path] => self.class_through(file_id, path),
            ["outside", name] => Found::One(Node::Outside(format!("builtins\t{name}"))),
            _ => Found::Doubt,
        }
    }

    /// The method `method` that an object of the class `name` of the file
    /// `file_id` has by the order of Python through all its bases (0906). Only
    /// for a class with bases. `None` in doubt.
    fn method_by_order(
        &mut self,
        file_id: i64,
        name: &str,
        method: &str,
    ) -> Option<&'a ResolveCandidate> {
        self.row(file_id, &format!("{GIVEN_BASES}{name}"))
            .filter(|row| row.lines().any(|line| line != "closed"))?;
        let mut closed = false;
        let start = Node::Class(file_id, name.to_string());
        let line = order_of(start, &mut |file_id: i64, name: &str| {
            self.bases_of(file_id, name, &mut closed)
        })?;
        // `self.name = ..` of any class of the order hides the method from its
        // objects (0845).
        let takes = |node: &Node| match node {
            Node::Class(file_id, name) => self
                .row(*file_id, &format!("{GIVEN_OBJECT}{name}"))
                .is_some_and(|values| values.lines().any(|value| value == method)),
            Node::Outside(_) => false,
        };
        if closed || line.all.iter().any(takes) {
            return None;
        }
        // Python changes `__name` to hold the name of its class.
        let private = method.starts_with("__") && !method.ends_with("__");
        self.object = true;
        // Where the order is not known further, nothing is found either.
        for (at, node) in line.next.iter().enumerate() {
            // A class from outside can have the method.
            let Node::Class(file_id, name) = node else {
                return None;
            };
            if private && at > 0 {
                return None;
            }
            match self.method_of_class(*file_id, name, method) {
                Answer::One(target) => return Some(target),
                Answer::Nothing => {}
                Answer::Doubt => return None,
            }
        }
        None
    }

    /// What `owner.name = Y` of the file `file_id` gives: the function `Y`,
    /// and for `new owner.name()` also the constructor of the class `Y` (0846).
    fn member_in(&mut self, file_id: i64, owner: &str, name: &str, constructs: bool) -> Answer<'a> {
        let Some(row) = self.row(file_id, &format!("{GIVEN_MEMBER}{owner}.{name}")) else {
            return Answer::Nothing;
        };
        // The names asked on the way to `owner` stay as they are.
        let asked = std::mem::take(&mut self.asked);
        let member = self.member.take();
        let parts: Vec<&str> = row.split('\t').collect();
        let answer = match parts.as_slice() {
            ["def", local] => self.declared(file_id, local),
            ["class", local] if constructs => {
                self.constructs = true;
                self.method_in(file_id, local, "constructor")
            }
            ["from", module, taken] => match self.file_of(file_id, module) {
                Some(file) => self.value_given(file, taken, constructs),
                None => Answer::Nothing,
            },
            ["mod", module] => match self.file_of(file_id, module) {
                Some(file) => self.value_itself(file, constructs),
                None => Answer::Nothing,
            },
            _ => Answer::Nothing,
        };
        self.constructs = false;
        self.member = member;
        self.asked = asked;
        answer
    }

    /// The function that `file_id` gives out as `name`, or the constructor of
    /// the class that it gives out so.
    fn value_given(&mut self, file_id: i64, name: &str, constructs: bool) -> Answer<'a> {
        if name == "default" && self.row(file_id, GIVEN_ITSELF).is_some() {
            return self.value_itself(file_id, constructs);
        }
        let answer = self.name(file_id, name, 1);
        if !constructs || matches!(answer, Answer::One(_)) {
            return answer;
        }
        self.asked.clear();
        self.constructs = true;
        self.method_given(file_id, name, "constructor", 1)
    }

    /// The same for the function or class that the module `file_id` is.
    fn value_itself(&mut self, file_id: i64, constructs: bool) -> Answer<'a> {
        if let Some(function) = function_of_module(self.input, file_id) {
            return Answer::One(function);
        }
        if !constructs {
            return Answer::Nothing;
        }
        self.constructs = true;
        self.method_of_itself(file_id, "constructor")
    }

    /// The class that the return type of `function` names, as written, and
    /// whether it is an `async` function.
    fn return_row(&self, function: &ResolveCandidate) -> Option<(&'a str, bool)> {
        let key = if function.qualified_name.is_empty() {
            &function.symbol_name
        } else {
            &function.qualified_name
        };
        let line = self.row(function.file_id, &format!("{GIVEN_RETURN}{key}"))?;
        Some(match line.strip_prefix("await\t") {
            Some(class) => (class, true),
            None => (line, false),
        })
    }

    /// What `class` of [`Self::return_row`] is in the file of `function`: the
    /// file and the name, whether it is behind a module, and whether it is a
    /// class or interface that the file of a script declares.
    fn class_named(
        &mut self,
        function: &ResolveCandidate,
        class: &'a str,
    ) -> Option<(i64, &'a str, bool, bool)> {
        if self.python {
            // `models.Kit`: the module by the names of the file of the function
            // (0904).
            return match class.rsplit_once('.') {
                Some((module, class)) => {
                    let rows = self.row(function.file_id, &format!("{GIVEN_NAME}{module}"))?;
                    let file = self.one_module(function.file_id, module, rows, 0)?;
                    Some((file, class, true, false))
                }
                None => Some((function.file_id, class, false, false)),
            };
        }
        match class.split('\t').collect::<Vec<_>>().as_slice() {
            ["class", name] => Some((function.file_id, *name, false, true)),
            ["from", module, member] => {
                let file = self.file_of(function.file_id, module)?;
                Some((file, *member, false, false))
            }
            _ => None,
        }
    }

    /// The method `method` of the object that the file `file_id` holds as
    /// `name` (0911): that of the class that makes it, else of its written type,
    /// else of the return type of the function that gives it, as for a variable
    /// of the calling file (0903). `Doubt` when nothing says a class.
    fn object_value(&mut self, file_id: i64, name: &str, method: &str) -> Answer<'a> {
        let Some(row) = self.row(file_id, &format!("{GIVEN_VALUE}{name}")) else {
            return Answer::Doubt;
        };
        let mut made = None;
        let mut typed = None;
        for line in row.lines() {
            match line.split_once('\t') {
                Some(("holds", names)) if names.split('\t').any(|held| held == method) => {
                    return Answer::Doubt;
                }
                Some(("holds", _)) => {}
                Some(("type", origin)) => typed = Some(origin),
                Some((kind, origin)) => made = Some((kind, origin)),
                None => {}
            }
        }
        self.valued = true;
        // The class of the object is asked, not a further object.
        let instance = std::mem::replace(&mut self.instance, false);
        let object = std::mem::replace(&mut self.object, true);
        let climbs = std::mem::replace(&mut self.climbs, MAX_ABOVE);
        let asked = std::mem::take(&mut self.asked);
        let answer = self.value_method(file_id, made, typed, method);
        self.instance = instance;
        self.object = object;
        self.climbs = climbs;
        self.asked = asked;
        match answer {
            Answer::Nothing => Answer::Doubt,
            found => found,
        }
    }

    /// The same, from the lines of the row: how it is made and its written type.
    fn value_method(
        &mut self,
        file_id: i64,
        made: Option<(&str, &str)>,
        typed: Option<&str>,
        method: &str,
    ) -> Answer<'a> {
        // A call of Python makes an object or asks a function.
        let function = made
            .filter(|(kind, _)| *kind != "new")
            .and_then(|(_, origin)| self.origin_function(file_id, origin));
        if let Some((kind, origin)) = made
            && function.is_none()
            && (kind == "new" || (self.python && kind == "call"))
        {
            let found = self.origin_method(file_id, origin, method);
            if !matches!(found, Answer::Nothing) {
                return found;
            }
        }
        if let Some(origin) = typed {
            self.written = true;
            self.asked.clear();
            let found = self.origin_method(file_id, origin, method);
            self.written = false;
            if !matches!(found, Answer::Nothing) {
                return found;
            }
        }
        let Some((function, (kind, _))) = function.zip(made) else {
            return Answer::Nothing;
        };
        let Some((class, awaited)) = self.return_row(function) else {
            return Answer::Nothing;
        };
        // `await` of a script also takes what is no promise (0907).
        let wrong = if self.python {
            awaited != (kind == "await")
        } else {
            awaited && kind != "await"
        };
        if wrong {
            return Answer::Nothing;
        }
        let Some((file, class, _, local)) = self.class_named(function, class) else {
            return Answer::Nothing;
        };
        self.written = true;
        self.asked.clear();
        let found = if local {
            self.method_in(file, class, method)
        } else {
            self.method_given(file, class, method, 0)
        };
        self.written = false;
        found
    }

    /// The function that the file `file_id` names by `origin` of a `#val:` row;
    /// `None` for a class and in doubt.
    fn origin_function(&mut self, file_id: i64, origin: &str) -> Option<&'a ResolveCandidate> {
        self.asked.clear();
        let answer = match origin.split('\t').collect::<Vec<_>>().as_slice() {
            ["def", name] => self.declared(file_id, name),
            ["from", module, member] => {
                let file = self.file_of(file_id, module)?;
                self.name(file, member, 0)
            }
            ["through", module, member, name] => {
                let file = self.origin_module(file_id, module, member)?;
                self.name(file, name, 0)
            }
            _ => return None,
        };
        match answer {
            Answer::One(function) => Some(function),
            _ => None,
        }
    }

    /// The method of the class that the file `file_id` names by `origin`.
    fn origin_method(&mut self, file_id: i64, origin: &str, method: &str) -> Answer<'a> {
        self.asked.clear();
        match origin.split('\t').collect::<Vec<_>>().as_slice() {
            ["class", name] => self.method_in(file_id, name, method),
            ["from", module, member] => match self.file_of(file_id, module) {
                Some(file) => self.method_given(file, member, method, 0),
                None => Answer::Nothing,
            },
            ["through", module, member, name] => {
                match self.origin_module(file_id, module, member) {
                    Some(file) => self.method_given(file, name, method, 0),
                    None => Answer::Nothing,
                }
            }
            ["itself", module] => match self.file_of(file_id, module) {
                Some(file) => self.method_of_itself(file, method),
                None => Answer::Nothing,
            },
            _ => Answer::Nothing,
        }
    }

    /// The module `module`, or what it has as `member`.
    fn origin_module(&self, file_id: i64, module: &str, member: &str) -> Option<i64> {
        let of = ModuleRef {
            module: module.to_string(),
            member: (!member.is_empty()).then(|| member.to_string()),
        };
        self.module(file_id, &of, 0)
    }

    /// The function `name` that the file `file_id` declares.
    fn declared(&self, file_id: i64, name: &str) -> Answer<'a> {
        let mut own = functions(self.input, name);
        own.retain(|c| c.file_id == file_id && c.symbol_kind == "Function");
        // `export default function () {}` or `() => ..` is `load.default`, a
        // name that `functions` leaves out (0817).
        if own.is_empty()
            && name == "default"
            && !self.python
            && self.row(file_id, GIVEN_ITSELF).is_none()
        {
            let input: &ResolveInput<'a> = self.input;
            let named = input.candidates_by_bare_name.get(name);
            own = named.map(|all| input.callable(all)).unwrap_or_default();
            own.retain(|c| c.file_id == file_id && is_default_export(c));
        }
        match own.as_slice() {
            [] => Answer::Nothing,
            [one] => Answer::One(one),
            _ => Answer::Doubt,
        }
    }
}

/// The method of the class that the object of the call is made of (0845), or
/// that the call names (0850): that of the class itself, or of one above it
/// (0898). `None` unless that is one sure method.
pub(crate) fn resolve_made(input: &ResolveInput<'_>) -> Option<ResolveResult> {
    target_of(input, input.reach?.made?).map(resolved)
}

/// The method that `made`, or else what it tries after it, surely means.
fn target_of<'a>(input: &ResolveInput<'a>, made: &Made) -> Option<&'a ResolveCandidate> {
    if let Some((first, rest)) = made.all.split_first() {
        let target = target_of(input, first)?;
        let same = rest.iter().all(|made| {
            target_of(input, made).is_some_and(|other| other.symbol_id == target.symbol_id)
        });
        return same.then_some(target);
    }
    let tried = || std::iter::successors(Some(made), |made| made.otherwise.as_deref());
    let found = tried().find_map(|made| match made.returned.as_deref() {
        Some(returned) => resolve_returned(input, &made.method, returned, false),
        None => resolve_one(input, made),
    });
    // Only then the order of Python through all bases (0906).
    found.or_else(|| {
        tried().find_map(|made| match made.returned.as_deref() {
            Some(returned) => resolve_returned(input, &made.method, returned, true),
            None => ordered_one(input, made),
        })
    })
}

/// The method that the class of `made` has by the order of Python (0906). All
/// classes that the name can be have to mean the same one.
fn ordered_one<'a>(input: &ResolveInput<'a>, made: &Made) -> Option<&'a ResolveCandidate> {
    let mut search = Search::python(input)?;
    let caller = input.caller_file_id;
    if let Some(class) = made.own.as_deref() {
        return search.method_by_order(caller, class, &made.method);
    }
    let mut found: Option<&ResolveCandidate> = None;
    for of in &made.from {
        let (file, class) = match (made.within.as_deref(), of.member.as_deref()) {
            (Some(class), _) => (search.module(caller, of, 0)?, class),
            (None, Some(member)) => (search.file_of(caller, &of.module)?, member),
            (None, None) => return None,
        };
        let Found::One(Node::Class(file, class)) =
            search.class_given(file, class, 0, &mut HashSet::new())
        else {
            return None;
        };
        let target = search.method_by_order(file, &class, &made.method)?;
        if found.is_some_and(|other| other.symbol_id != target.symbol_id) {
            return None;
        }
        found = Some(target);
    }
    found
}

/// A class of a Python file, by the file and its name.
pub(crate) type PythonClass = (i64, String);

/// Each class of Python with each class of the project that a base of it surely
/// is (0909). A base that is not sure leaves out only itself.
pub(crate) fn python_class_bases(
    imports: Imports<'_>,
    files: &FileFacts,
) -> Vec<(PythonClass, PythonClass)> {
    // A search is made for a call; only its file and its imports matter here.
    let candidates = HashMap::new();
    let bindings = HashMap::new();
    let modules = HashMap::new();
    let mut found = Vec::new();
    for (&file_id, rows) in imports.bindings {
        let input = ResolveInput {
            callee_name: "",
            caller_file_id: file_id,
            candidates_by_bare_name: &candidates,
            candidates_by_qualified: &candidates,
            caller_module_path: None,
            caller_bindings: &bindings,
            module_path_by_file: &modules,
            rust_method_call: None,
            files,
            imports: Some(imports),
            reach: None,
        };
        let Some(search) = Search::python(&input) else {
            continue;
        };
        for (key, row) in rows {
            let Some(name) = key.strip_prefix(GIVEN_BASES) else {
                continue;
            };
            for line in row.source_path.lines() {
                if let Found::One(Node::Class(above_file, above)) = search.base_of(file_id, line) {
                    found.push(((file_id, name.to_string()), (above_file, above)));
                }
            }
        }
    }
    found
}

/// `self.name()` or `cls.name()` in a method of the class `class` of the calling
/// file, by the order of Python through all classes above it (0906).
pub(crate) fn resolve_order(input: &ResolveInput<'_>, class: &str) -> Option<ResolveResult> {
    let method = input
        .callee_name
        .rsplit_once('.')
        .map_or(input.callee_name, |(_, method)| method);
    Search::python(input)?
        .method_by_order(input.caller_file_id, class, method)
        .map(resolved)
}

/// The method `method` of the class that the return type of a call names
/// (0903). The type means what it means in the file of the function.
fn resolve_returned<'a>(
    input: &ResolveInput<'a>,
    method: &str,
    returned: &Returned,
    ordered: bool,
) -> Option<&'a ResolveCandidate> {
    // A search keeps what it has asked and climbed, so each step has its own.
    let search = || Search::of(input);
    let python = input.family(input.caller_file_id)? == Family::Python;
    // The order of all bases is Python's.
    if ordered && !python {
        return None;
    }
    // A call through a module comes before a method, as for a direct call.
    let mut function = match returned.function.as_ref() {
        Some(called) => search()?.function(called),
        None => Answer::Nothing,
    };
    if matches!(function, Answer::Nothing)
        && let Some(call) = returned.method.as_deref()
        && let Some(found) = target_of(input, call)
    {
        function = Answer::One(found);
    }
    let Answer::One(function) = function else {
        return None;
    };
    let mut search = search()?;
    let (class, awaited) = search.return_row(function)?;
    // `await` of a script also takes what is no promise (0907).
    let wrong = if python {
        awaited != returned.awaited
    } else {
        awaited && !returned.awaited
    };
    if wrong {
        return None;
    }
    // Asked of the class that the call is made on, not of the one that
    // declares the function.
    if class == if python { "Self" } else { "this" } {
        return target_of(input, returned.object.as_deref()?);
    }
    let (file, class, through, local) = search.class_named(function, class)?;
    let target = if ordered {
        // By the order of Python through all bases of that class (0906).
        let Found::One(Node::Class(at, name)) =
            search.class_given(file, class, 0, &mut HashSet::new())
        else {
            return None;
        };
        search.method_by_order(at, &name, method)?
    } else {
        search.written = true;
        search.object = true;
        search.climbs = MAX_ABOVE;
        let answer = if local {
            search.method_in(file, class, method)
        } else {
            search.method_given(file, class, method, 0)
        };
        let Answer::One(target) = answer else {
            return None;
        };
        target
    };
    let owner = target
        .qualified_name
        .rsplit_once('.')
        .map(|(owner, _)| owner);
    // The calling file can write such a class as `lib.Kit` too.
    let replaced = returned.replaced.iter().any(|name| {
        let last = name.rsplit('.').next().filter(|_| through);
        name == class || last == Some(class) || Some(name.as_str()) == owner
    });
    (!replaced).then_some(target)
}

/// The method of the class that the fields of `field` hold of an object of the
/// type that `made` names (0912). Every type that the name can be has to mean
/// the same one.
fn resolve_field<'a>(
    input: &ResolveInput<'a>,
    made: &Made,
    field: &OfField,
) -> Option<&'a ResolveCandidate> {
    let search = Search::of(input)?;
    let caller = input.caller_file_id;
    let mut roots = Vec::new();
    if let Some(own) = made.own.as_deref() {
        roots.push((caller, Type::Local(own)));
    } else {
        for of in &made.from {
            let file = search.file_of(caller, &of.module)?;
            let root = match of.member.as_deref() {
                Some(member) => Type::Given(member),
                None => {
                    let line = search.row(file, GIVEN_ITSELF)?;
                    let ("class", owner) = line.split_once('\t')? else {
                        return None;
                    };
                    Type::Local(owner)
                }
            };
            roots.push((file, root));
        }
    }
    let mut found: Option<&ResolveCandidate> = None;
    for (file, root) in roots {
        let (file, held) = search.behind_fields(file, root, &field.path)?;
        let target = method_of_type(input, file, held, &made.method)?;
        if found.is_some_and(|other| other.symbol_id != target.symbol_id) {
            return None;
        }
        found = Some(target);
    }
    let target = found?;
    let owner = target.qualified_name.rsplit_once('.')?.0;
    let replaced = field.replaced.iter().any(|name| name == owner);
    (!replaced).then_some(target)
}

/// The method `method` of an object of the type `held` of the file `file_id`, as
/// for a return type that names it.
fn method_of_type<'a>(
    input: &ResolveInput<'a>,
    file_id: i64,
    held: Type<'_>,
    method: &str,
) -> Option<&'a ResolveCandidate> {
    let mut search = Search::of(input)?;
    search.written = true;
    search.object = true;
    search.climbs = MAX_ABOVE;
    let answer = match held {
        Type::Local(class) => search.method_in(file_id, class, method),
        Type::Given(name) => {
            // Its own declaration goes before a star of the file.
            match search.row(file_id, &format!("{GIVEN_FIELD_AS}{name}")) {
                Some(local) => search.method_in(file_id, local, method),
                None => search.method_given(file_id, name, method, 0),
            }
        }
        Type::Shape(_) => Answer::Nothing,
    };
    match answer {
        Answer::One(target) => Some(target),
        _ => None,
    }
}

/// The method of a class that the calling file says.
fn resolve_one<'a>(input: &ResolveInput<'a>, made: &Made) -> Option<&'a ResolveCandidate> {
    if let Some(field) = made.field.as_deref() {
        return resolve_field(input, made, field);
    }
    let python = match input.family(input.caller_file_id)? {
        Family::Python => true,
        Family::Script => false,
        _ => return None,
    };
    let mut search = Search {
        input,
        imports: input.imports?,
        python,
        asked: HashSet::new(),
        settled: false,
        lacks: false,
        held: false,
        constructs: false,
        itself: true,
        called: false,
        written: made.typed,
        // A `static` method of a script is no name of its objects (0907).
        object: python || !made.on_class,
        member: None,
        climbs: 0,
        instance: false,
        valued: false,
    };
    let caller = input.caller_file_id;
    let mut answer = Answer::Nothing;
    if let Some(class) = made.own.as_deref() {
        answer = search.method_in(caller, class, &made.method);
        if let (Answer::Nothing, Some(above)) = (answer, made.above.as_deref()) {
            answer = search.method_in(caller, above, &made.method);
        }
    }
    if matches!(answer, Answer::Nothing) {
        search.lacks = false;
        for of in &made.from {
            search.asked.clear();
            search.climbs = if made.only { 0 } else { MAX_ABOVE };
            let given = match made.within.as_deref() {
                Some(class) => match search.module(caller, of, 0) {
                    Some(file) => search.method_given(file, class, &made.method, 0),
                    None => Answer::Nothing,
                },
                None => search.method_of(caller, of, &made.method),
            };
            answer = answer.and(given);
        }
        // The other class that the name can be takes the method from above.
        if search.lacks {
            return None;
        }
    }
    match answer {
        Answer::One(target) => Some(target),
        _ => None,
    }
}

/// The target of `X.name()`, `<X.name />`, `new X.name()` or a value use of
/// `X.name` in a script that no other rule links, where `X.name = Y` is written
/// for the function or class `X`: `Y` (0846), or where the namespace `X`
/// exports the function `name` (0900). `X` is that of an import, or
/// except for a value use that of the calling file. `None` in doubt.
pub(crate) fn resolve_member(input: &ResolveInput<'_>, call: &CallEdge) -> Option<ResolveResult> {
    let reach = input.reach?;
    let evidence = call.evidence.as_str();
    let value = evidence.starts_with(VALUE_EVIDENCE);
    let constructs = evidence.starts_with("new_expr:");
    let written =
        value || constructs || evidence.starts_with("method_call:") || evidence.starts_with("jsx:");
    if !written
        || call.call_kind == CallKind::Dynamic
        || evidence.ends_with(ITSELF_EVIDENCE)
        || evidence.ends_with(OWN_EVIDENCE)
        || this_mark(evidence).is_some()
        || init_mark(evidence).is_some()
        || input.family(input.caller_file_id)? != Family::Script
    {
        return None;
    }
    let (owner, name) = input.callee_name.split_once('.')?;
    if name.contains('.') {
        return None;
    }
    let modules = if constructs {
        reach.class_from
    } else {
        reach.receiver
    };
    let mut search = Search {
        input,
        imports: input.imports?,
        python: false,
        asked: HashSet::new(),
        settled: false,
        lacks: false,
        held: false,
        constructs: false,
        itself: true,
        called: false,
        written: false,
        object: false,
        member: None,
        climbs: 0,
        instance: false,
        valued: false,
    };
    let caller = input.caller_file_id;
    let mut answer = Answer::Nothing;
    if reach.hidden.declared && !value {
        answer = search.member_in(caller, owner, name, constructs);
    } else {
        for of in modules {
            search.asked.clear();
            search.member = Some(constructs);
            answer = answer.and(search.method_of(caller, of, name));
        }
    }
    match answer {
        Answer::One(target) => Some(resolved(target)),
        _ => None,
    }
}

/// The target of `receiver.name` when the receiver is a module of the project
/// that has the function `name`, or in a script a class or function that it
/// imports with the method `name`; also of `new Receiver().name` there (0818).
/// `None` for every other call. `on_object` says that it is one on `new
/// Receiver()`, which also has the methods of the classes above (0898).
pub(crate) fn resolve_module_call(
    input: &ResolveInput<'_>,
    on_object: bool,
) -> Option<ResolveResult> {
    let receiver = input.reach?.receiver;
    if receiver.is_empty() {
        return None;
    }
    let (path, function) = match input.callee_name.rsplit_once('.') {
        Some((_, function)) => (true, function),
        None => (false, input.callee_name),
    };
    let python = match input.family(input.caller_file_id)? {
        Family::Python => true,
        Family::Script => false,
        _ => return None,
    };
    let mut search = Search {
        input,
        imports: input.imports?,
        python,
        asked: HashSet::new(),
        settled: false,
        lacks: false,
        held: false,
        constructs: false,
        itself: true,
        called: false,
        written: false,
        object: false,
        member: None,
        climbs: 0,
        instance: false,
        valued: false,
    };
    let mut answer = Answer::Nothing;
    // Several places, as with `try: import fast as m`: one function at most.
    for of in receiver {
        if path && let Some(file) = search.module(input.caller_file_id, of, 0) {
            search.asked.clear();
            answer = answer.and(search.name(file, function, 0));
        }
    }
    if !python && matches!(answer, Answer::Nothing) {
        // `new Kit().run()` is a call on an object (0898).
        let climbs = if on_object { MAX_ABOVE } else { 0 };
        for of in receiver {
            search.asked.clear();
            search.climbs = climbs;
            answer = answer.and(search.method_of(input.caller_file_id, of, function));
        }
    }
    match answer {
        Answer::One(target) => Some(resolved(target)),
        _ => search.held.then(|| unresolved(input.callee_name)),
    }
}

/// The target of a plain name of a script that an import gives (0817): the
/// function that the other file gives out under the imported name, whatever the
/// name is here; the module itself, or `default` of a file that is one function,
/// is that function (0814). `None` unless that is one sure function.
pub(crate) fn resolve_given(input: &ResolveInput<'_>) -> Option<ResolveResult> {
    let given = input.reach?.given;
    if given.is_empty() {
        return None;
    }
    let imports = input.imports?;
    let mut search = Search {
        input,
        imports,
        python: false,
        asked: HashSet::new(),
        settled: false,
        lacks: false,
        held: false,
        constructs: false,
        itself: true,
        called: false,
        written: false,
        object: false,
        member: None,
        climbs: 0,
        instance: false,
        valued: false,
    };
    let mut answer = Answer::Nothing;
    for of in given {
        let file = imports
            .index
            .only_script_file(input.caller_file_id, &of.module)?;
        let next = match of.member.as_deref() {
            Some(member) if member != "default" || search.row(file, GIVEN_ITSELF).is_none() => {
                search.asked.clear();
                search.name(file, member, 0)
            }
            _ => Answer::One(function_of_module(input, file)?),
        };
        answer = answer.and(next);
    }
    match answer {
        Answer::One(target) => Some(resolved(target)),
        _ => None,
    }
}

/// The method of the class of an object that another module holds (0911):
/// `logger.info()` of `from log import logger`, also `log.logger.info()`. Asked
/// only where no other rule links the call. `None` unless that is one sure
/// method.
pub(crate) fn resolve_imported_object(
    input: &ResolveInput<'_>,
    call: &CallEdge,
) -> Option<ResolveResult> {
    if call.call_kind != CallKind::MethodCall || !call.evidence.starts_with("method_call:") {
        return None;
    }
    let mut search = Search::of(input)?;
    let reach = input.reach?;
    // Python keeps what the receiver can be as for a class (0850).
    let made = if search.python {
        reach.made.filter(|made| {
            made.on_class
                && !made.given
                && made.own.is_none()
                && made.returned.is_none()
                && made.all.is_empty()
        })?
    } else {
        reach.object?
    };
    let caller = input.caller_file_id;
    let mut answer = Answer::Nothing;
    for of in &made.from {
        search.asked.clear();
        search.instance = true;
        let found = match made.within.as_deref() {
            Some(name) => match search.module(caller, of, 0) {
                Some(file) => search.method_given(file, name, &made.method, 0),
                None => Answer::Nothing,
            },
            None => search.method_of(caller, of, &made.method),
        };
        answer = answer.and(found);
    }
    match answer {
        Answer::One(target) if search.valued => Some(resolved(target)),
        _ => None,
    }
}

/// `this.name` or `super.name` in a script whose class extends an imported one
/// (0816), or `self.name` and `super().name` of such a class of Python (0823):
/// the method of that class, or of one above it (0898). Never a function of a
/// module. `base` is the name under which the file imports the class.
pub(crate) fn resolve_super(
    input: &ResolveInput<'_>,
    base: &str,
    method: &str,
) -> Option<ResolveResult> {
    let receiver = input.reach?.receiver;
    let python = match input.family(input.caller_file_id)? {
        Family::Python => true,
        Family::Script => false,
        _ => return None,
    };
    let mut search = Search {
        input,
        imports: input.imports?,
        python,
        asked: HashSet::new(),
        settled: false,
        lacks: false,
        held: false,
        constructs: false,
        itself: true,
        called: false,
        written: false,
        object: false,
        member: None,
        climbs: 0,
        instance: false,
        valued: false,
    };
    let mut answer = Answer::Nothing;
    let several = search.row(input.caller_file_id, &format!("{GIVEN_SEVERAL}{base}"));
    let climbs = if several.is_some() { 0 } else { MAX_ABOVE };
    for of in receiver {
        search.asked.clear();
        search.climbs = climbs;
        answer = answer.and(search.method_of(input.caller_file_id, of, method));
    }
    match answer {
        Answer::One(target) => Some(resolved(target)),
        _ => None,
    }
}

/// Whether the files of the project do not say which class or function the
/// receiver of a script's `X.name()` is, as behind `module.exports = { ...models }`
/// or `module.exports = require('./list')` (0818).
pub(super) fn owner_is_open(input: &ResolveInput<'_>) -> bool {
    let (Some(reach), Some(imports)) = (input.reach, input.imports) else {
        return false;
    };
    let method = input.callee_name.rsplit('.').next().unwrap_or_default();
    let mut search = Search {
        input,
        imports,
        python: false,
        asked: HashSet::new(),
        settled: false,
        lacks: false,
        held: false,
        constructs: false,
        itself: true,
        called: false,
        written: false,
        object: false,
        member: None,
        climbs: 0,
        instance: false,
        valued: false,
    };
    for of in reach.receiver {
        search.asked.clear();
        search.method_of(input.caller_file_id, of, method);
    }
    !search.settled
}

/// `new Owner(..).name()` in a script, where the file declares `Owner` (0818):
/// its method, or that of a class above it (0898), and no function when a class
/// on the way gives the name another value (0900). `None` when there is none,
/// and when a parameter, a local or an import has the name `Owner` there.
pub(crate) fn resolve_constructed(input: &ResolveInput<'_>, owner: &str) -> Option<ResolveResult> {
    if input.reach.is_some_and(|reach| reach.hidden.class) {
        return None;
    }
    let named = input
        .candidates_by_qualified
        .get(&format!("{owner}.{}", input.callee_name));
    let mut found = named.map(|all| input.callable(all)).unwrap_or_default();
    found.retain(|c| c.file_id == input.caller_file_id);
    match found.as_slice() {
        [] => {
            let mut search = Search {
                input,
                imports: input.imports?,
                python: false,
                asked: HashSet::new(),
                settled: false,
                lacks: false,
                held: false,
                constructs: false,
                itself: true,
                called: false,
                written: false,
                object: true,
                member: None,
                climbs: MAX_ABOVE,
                instance: false,
                valued: false,
            };
            match search.method_above(input.caller_file_id, owner, input.callee_name) {
                Answer::One(target) => Some(resolved(target)),
                _ => search.held.then(|| unresolved(input.callee_name)),
            }
        }
        [one] => Some(resolved(one)),
        _ => Some(ambiguous(input.callee_name)),
    }
}

/// The class `name` of the file `file_id` (0899).
fn class_of<'a>(
    input: &ResolveInput<'a>,
    file_id: i64,
    name: &str,
) -> Option<&'a ResolveCandidate> {
    // A name without a class around it is only in the table of bare names.
    let named: &'a Vec<ResolveCandidate> = input.candidates_by_bare_name.get(name)?;
    let mut classes = named.iter().filter(|c| {
        c.file_id == file_id
            && c.symbol_kind == "Class"
            && (c.qualified_name.is_empty() || c.qualified_name == name)
    });
    classes
        .next()
        .filter(|_| classes.next().is_none() && !input.minified(file_id))
}

/// The constructor that `new Kit()` of a script or `Kit()` of Python runs, also
/// `super(..)` and `super().__init__()` (0822): that of the class that the code
/// names, when it surely is one class of the project that declares it, in Python
/// also as `__new__` (0902). The class itself when it surely declares none (0899). Which
/// class that is follows the rules of a method of a class. `None` for every
/// other call and in doubt.
pub(crate) fn resolve_constructor(
    input: &ResolveInput<'_>,
    evidence: &str,
) -> Option<ResolveResult> {
    let reach = input.reach?;
    let (python, method) = match input.family(input.caller_file_id)? {
        Family::Python => (true, "__init__"),
        Family::Script => (false, "constructor"),
        _ => return None,
    };
    let mark = init_mark(evidence);
    let made = made_mark(evidence);
    if made.is_some() && reach.hidden.class {
        return None;
    }
    let itself = || Some(resolved(class_of(input, input.caller_file_id, made?)?));
    if let Some(InitMark::Own(name)) = mark {
        if reach.hidden.class {
            return None;
        }
        let named = input.candidates_by_qualified.get(name)?;
        let mut found = input.callable(named);
        found.retain(|c| c.file_id == input.caller_file_id);
        return match found.as_slice() {
            [one] => Some(resolved(one)),
            _ => None,
        };
    }
    // The class of `lib.Kit()` is in the module `lib`; a base class is marked.
    let dotted = match mark {
        Some(_) => None,
        None => input.callee_name.rsplit_once('.'),
    };
    let classes = match dotted {
        Some(_) if python && evidence.starts_with("method_call:") => reach.receiver,
        _ => reach.class_from,
    };
    if classes.is_empty() {
        return itself();
    }
    let mut search = Search {
        input,
        imports: input.imports?,
        python,
        asked: HashSet::new(),
        settled: false,
        lacks: false,
        held: false,
        constructs: true,
        itself: mark.is_none(),
        called: python && !(mark.is_some() && evidence.starts_with("method_call:")),
        written: false,
        object: false,
        member: None,
        climbs: 0,
        instance: false,
        valued: false,
    };
    let mut answer = Answer::Nothing;
    for of in classes {
        search.asked.clear();
        let next = match dotted {
            Some((_, class)) => match search.module(input.caller_file_id, of, 0) {
                Some(file) => {
                    search.asked.clear();
                    search.method_given(file, class, method, 0)
                }
                None => Answer::Nothing,
            },
            None => search.method_of(input.caller_file_id, of, method),
        };
        answer = answer.and(next);
    }
    match answer {
        Answer::One(target) => Some(resolved(target)),
        _ => itself(),
    }
}
