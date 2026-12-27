//! A call through the name of a module, `lib.work()` (0803).
//!
//! `call_graph::Receivers` says which module the name in front of the function
//! is where the call stands. Here the module is found among the indexed files
//! and the function in what that file gives out, see `module_exports`. Only a
//! sure target is an answer. In doubt there is none and the call is resolved as
//! any other.

use super::imports::{Imports, functions};
use super::{Family, ResolveCandidate, ResolveInput, ResolveResult, resolved};
use crate::index::module_exports::{GIVEN, GIVEN_NAME, GIVEN_STAR};
use std::collections::HashSet;

/// How many files are followed behind one name.
const MAX_DEPTH: usize = 8;

/// A module as the import of a file writes it: `a.b` of `import a.b` or
/// `./a` of a script, and for `from pkg import lib` the module `pkg` with the
/// member `lib`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ModuleRef {
    pub(crate) module: String,
    pub(crate) member: Option<String>,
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

struct Search<'s, 'a> {
    input: &'s ResolveInput<'a>,
    imports: Imports<'a>,
    python: bool,
    /// The names of files that were asked, so that a cycle ends.
    asked: HashSet<(i64, String)>,
}

/// The module `member` below the Python module `module`.
fn submodule(module: &str, member: &str) -> String {
    if module.ends_with('.') {
        format!("{module}{member}")
    } else {
        format!("{module}.{member}")
    }
}

impl<'a> Search<'_, 'a> {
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
        self.file_of(from, &submodule(&of.module, member))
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
                // A module is no function.
                ["mod", _] => {}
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

    /// The function `name` that the file `file_id` declares.
    fn declared(&self, file_id: i64, name: &str) -> Answer<'a> {
        let mut own = functions(self.input, name);
        own.retain(|c| c.file_id == file_id && c.symbol_kind == "Function");
        match own.as_slice() {
            [] => Answer::Nothing,
            [one] => Answer::One(one),
            _ => Answer::Doubt,
        }
    }
}

/// The target of `receiver.name` when the receiver is a module of the project
/// that has the function `name`. `None` for every other call.
pub(crate) fn resolve_module_call(input: &ResolveInput<'_>) -> Option<ResolveResult> {
    let receiver = input.reach?.receiver;
    if receiver.is_empty() {
        return None;
    }
    let (_, function) = input.callee_name.rsplit_once('.')?;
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
    };
    let mut answer = Answer::Nothing;
    // Several places, as with `try: import fast as m`: one function at most.
    for of in receiver {
        if let Some(file) = search.module(input.caller_file_id, of, 0) {
            search.asked.clear();
            answer = answer.and(search.name(file, function, 0));
        }
    }
    match answer {
        Answer::One(target) => Some(resolved(target)),
        _ => None,
    }
}
