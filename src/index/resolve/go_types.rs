//! A Go method call follows the written type of its receiver (0877).
//!
//! A type is a folder and a name. A method is looked for in the type, and then
//! in what it embeds, level by level, as Go does it. Where the type of the
//! receiver is not known, the rule by name of [`super::go`] stays.

use super::go::{GoProject, folder_of, ignored, one_of};
use super::{Family, ImportIndex, ResolveCandidate, ResolveInput, ResolveResult};
use super::{ambiguous, unresolved};
use crate::index::languages::go::facts::{
    GoDecl, GoExpr, GoFact, GoStart, GoStep, GoType, META_GO,
};
use std::collections::{BTreeMap, HashSet};

/// Raise when Go files of an older index must be read again.
pub(crate) const GO_FACTS_KEY: &str = "go_facts";
pub(crate) const GO_FACTS: &str = "2";

/// How far a type, a value or an embedding is followed.
const DEPTH: usize = 32;
/// The most types on one level of embedding.
const LEVEL: usize = 64;

/// The packages from outside whose functions hand back the types that they are
/// given.
const HANDING_BACK: [&str; 8] = [
    "cmp",
    "golang.org/x/exp/maps",
    "golang.org/x/exp/slices",
    "iter",
    "maps",
    "slices",
    "unique",
    "weak",
];

/// Where the type of a receiver is not known, a method of an interface is not
/// counted beside a method of another type. `false` switches that off.
const TYPE_METHODS_FIRST: bool = true;

const BUILTIN_TYPES: [&str; 22] = [
    "any",
    "bool",
    "byte",
    "comparable",
    "complex128",
    "complex64",
    "error",
    "float32",
    "float64",
    "int",
    "int16",
    "int32",
    "int64",
    "int8",
    "rune",
    "string",
    "uint",
    "uint16",
    "uint32",
    "uint64",
    "uint8",
    "uintptr",
];

impl ImportIndex {
    /// `symbols` are `(symbol_id, metadata)` of all indexed symbols.
    pub(crate) fn read_go<'a>(
        &mut self,
        symbols: impl IntoIterator<Item = (i64, Option<&'a str>)>,
    ) {
        let key = format!("\"{META_GO}\"");
        self.go_facts = symbols
            .into_iter()
            .filter_map(|(id, metadata)| {
                let metadata = metadata.filter(|m| m.contains(&key))?;
                let all: BTreeMap<String, String> = serde_json::from_str(metadata).ok()?;
                let facts = serde_json::from_str(all.get(META_GO)?).ok()?;
                Some((id, facts))
            })
            .collect();
    }
}

/// What an expression gives.
#[derive(Debug, Clone)]
enum Value {
    /// A type of the project.
    Of {
        folder: String,
        name: String,
    },
    /// A slice, map, channel or function type, and the file that writes it.
    Written(GoType, String),
    /// Surely a type from outside the project.
    Outside,
    /// A type from outside with type arguments: what it gives can be a type of
    /// the project.
    OutsideGeneric,
    Unknown,
}

/// What a type has for a name.
enum Member<'a> {
    Methods(Vec<&'a ResolveCandidate>),
    /// The type of a field, and the file that writes it.
    Field(GoType, &'a str),
    Ambiguous,
    /// It can come from a type that is not read.
    NotKnown,
    Absent,
}

/// What one level of embedding gives.
struct Level<'a> {
    found: Vec<Member<'a>>,
    /// The types of the next level.
    next: Vec<(String, String)>,
    /// A type of this level is not read.
    hidden: bool,
    /// A type that this level embeds is not read.
    hidden_next: bool,
}

struct Lookup<'i, 'a> {
    input: &'i ResolveInput<'a>,
    index: &'a ImportIndex,
}

fn in_test(path: &str) -> bool {
    path.ends_with("_test.go")
}

impl<'a> Lookup<'_, 'a> {
    fn go(&self) -> &'a GoProject {
        self.index.go()
    }

    /// The symbols `key` of the map that are of a Go file of `folder`, those of
    /// a `_test.go` file only from one.
    fn rows(
        &self,
        qualified: bool,
        key: &str,
        folder: &str,
        from: &str,
    ) -> Vec<(&'a ResolveCandidate, &'a str)> {
        let input = self.input;
        let map = if qualified {
            input.candidates_by_qualified
        } else {
            input.candidates_by_bare_name
        };
        let rows = map.get(key).map(Vec::as_slice).unwrap_or_default();
        rows.iter()
            .filter(|row| input.family(row.file_id) == Some(Family::Go))
            .filter_map(|row| Some((row, self.index.path_of(row.file_id)?)))
            .filter(|(_, path)| folder_of(path) == folder && (in_test(from) || !in_test(path)))
            .filter(|(_, path)| !ignored(path) || *path == from)
            .collect()
    }

    /// The top-level symbols `name` of one of `kinds`.
    fn named_rows(
        &self,
        name: &str,
        kinds: &[&str],
        folder: &str,
        from: &str,
    ) -> Vec<(&'a ResolveCandidate, &'a str)> {
        let mut rows = self.rows(false, name, folder, from);
        rows.retain(|(row, _)| {
            kinds.contains(&row.symbol_kind.as_str()) && !row.qualified_name.contains('.')
        });
        rows
    }

    /// The declaration of the type, with its file. `None` without one, and for
    /// declarations that differ, as behind build tags.
    fn declaration(&self, folder: &str, name: &str, from: &str) -> Option<(&'a GoDecl, &'a str)> {
        let index = self.index;
        let mut found = self
            .named_rows(name, &["Struct", "Interface", "Type"], folder, from)
            .into_iter()
            .filter_map(|(row, path)| Some((index.go_facts.get(&row.symbol_id)?, path)));
        let first = found.next()?;
        found.all(|other| self.same(first, other)).then_some(first)
    }

    /// The type `name` of the folder; for an alias what it stands for (0879),
    /// so [`Value::Of`] never names an alias.
    fn of_folder(&self, folder: &str, name: &str, from: &str) -> Option<Value> {
        self.of_folder_at(folder, name, from, 0)
    }

    /// [`Self::of_folder`] after `aliases` aliases; a cycle ends as unknown.
    fn of_folder_at(&self, folder: &str, name: &str, from: &str, aliases: usize) -> Option<Value> {
        let (declared, path) = self.declaration(folder, name, from)?;
        Some(match declared {
            GoDecl::Alias(_) if aliases >= DEPTH => Value::Unknown,
            GoDecl::Alias(target) => self.type_at(target, path, aliases + 1),
            _ => Value::Of {
                folder: folder.to_string(),
                name: name.to_string(),
            },
        })
    }

    /// Whether two declarations of one name, each with its file, say the same.
    /// Behind build tags they stand in files with other imports.
    fn same<T: GoFact>(&self, one: (&T, &str), other: (&T, &str)) -> bool {
        one.0 == other.0 || self.by_package(one) == self.by_package(other)
    }

    /// The fact with the packages that it names in place of all the imports that
    /// could be them.
    fn by_package<T: GoFact>(&self, (fact, from): (&T, &str)) -> T {
        let mut fact = fact.clone();
        fact.packages(&mut |x, paths| match self.imported(from, x, paths) {
            Some(Some(folder)) => {
                // The alias of a package of the project does not matter.
                x.clear();
                *paths = vec![folder];
            }
            Some(None) => {
                paths.retain(|word| {
                    word.starts_with('=') || self.go().package(from, word).0 == x.as_str()
                });
                for word in paths {
                    if let Some(path) = word.strip_prefix('=') {
                        *word = path.to_string();
                    }
                }
            }
            None if self.outside(from, x, paths) => paths.clear(),
            None => {}
        });
        fact
    }

    /// The folder of the project of the package `x` of the file `from`, or
    /// `None` for one from outside; `None` in all when no import is `x`.
    fn imported(&self, from: &str, x: &str, paths: &[String]) -> Option<Option<String>> {
        let mut found = paths
            .iter()
            .filter_map(|word| match word.strip_prefix('=') {
                Some(path) => Some(self.go().package(from, path).1),
                None => {
                    let (package, folder) = self.go().package(from, word);
                    (package == x).then_some(folder)
                }
            });
        match (found.next(), found.next()) {
            (Some(folder), None) => Some(folder),
            _ => None,
        }
    }

    /// The type that `written` means in the file `from`.
    fn type_of(&self, written: &GoType, from: &str) -> Value {
        self.type_at(written, from, 0)
    }

    /// [`Self::type_of`] after `aliases` aliases.
    fn type_at(&self, written: &GoType, from: &str, aliases: usize) -> Value {
        match written {
            GoType::Name {
                name,
                dots,
                generic,
            } => {
                if let Some(own) = self.of_folder_at(folder_of(from), name, from, aliases) {
                    return own;
                }
                let exported = name.starts_with(char::is_uppercase);
                let dotted = dots
                    .iter()
                    .filter_map(|path| self.go().folder(from, path))
                    .filter(|_| exported)
                    .find_map(|folder| self.of_folder_at(&folder, name, "", aliases));
                match dotted {
                    Some(found) => found,
                    None if BUILTIN_TYPES.contains(&name.as_str()) => Value::Outside,
                    None if self.outside_by_dot_import(from, name, dots) => {
                        if *generic {
                            Value::OutsideGeneric
                        } else {
                            Value::Outside
                        }
                    }
                    None => Value::Unknown,
                }
            }
            GoType::Qualified {
                x,
                paths,
                name,
                generic,
            } => {
                let outside = if *generic {
                    Value::OutsideGeneric
                } else {
                    Value::Outside
                };
                match self.imported(from, x, paths) {
                    Some(Some(folder)) => self
                        .of_folder_at(&folder, name, "", aliases)
                        .unwrap_or(Value::Unknown),
                    Some(None) => outside,
                    None if self.outside(from, x, paths) => outside,
                    None => Value::Unknown,
                }
            }
            GoType::Unknown => Value::Unknown,
            _ => Value::Written(written.clone(), from.to_string()),
        }
    }

    /// Whether `x` can only be a package from outside (0865).
    fn outside(&self, from: &str, x: &str, paths: &[String]) -> bool {
        self.go()
            .only_outside(from, x, paths.iter().map(String::as_str))
    }

    /// Whether the import `x` is surely one of [`HANDING_BACK`].
    fn hands_back(&self, from: &str, x: &str, paths: &[String]) -> bool {
        paths.iter().any(|word| {
            let path = match word.strip_prefix('=') {
                Some(path) => path,
                None if self.go().package(from, word).0 == x => word,
                None => return false,
            };
            HANDING_BACK.contains(&path)
        })
    }

    /// Whether `name`, which the file `from` does not declare, can only come
    /// from a dot import of a package from outside: there is one, and neither
    /// the folder nor a dot-imported folder of the project has the name.
    fn outside_by_dot_import(&self, from: &str, name: &str, dots: &[String]) -> bool {
        const DECLARING: [&str; 5] = ["Function", "Variable", "Struct", "Interface", "Type"];
        let mut folders = vec![(folder_of(from).to_string(), from)];
        let mut outside = false;
        for path in dots {
            match self.go().package(from, path).1 {
                Some(folder) => folders.push((folder, "")),
                None => outside = true,
            }
        }
        outside
            && folders
                .iter()
                .all(|(folder, seen)| self.named_rows(name, &DECLARING, folder, seen).is_empty())
    }

    /// The members `name` of the type, by Go's rule of depth.
    fn member(&self, folder: &str, ty: &str, name: &str, from: &str) -> Member<'a> {
        let mut level = vec![(folder.to_string(), ty.to_string())];
        let mut seen: HashSet<(String, String)> = HashSet::new();
        let mut hidden = false;
        for _ in 0..DEPTH {
            let mut at = Level {
                found: Vec::new(),
                next: Vec::new(),
                hidden,
                hidden_next: false,
            };
            for one in &level {
                if !seen.contains(one) {
                    self.look(one, name, from, &mut at);
                }
            }
            seen.extend(level);
            if at.found.len() > 1 {
                return Member::Ambiguous;
            }
            if let Some(found) = at.found.pop() {
                return if at.hidden { Member::NotKnown } else { found };
            }
            if at.hidden || at.next.len() > LEVEL {
                return Member::NotKnown;
            }
            if at.next.is_empty() {
                return if at.hidden_next {
                    Member::NotKnown
                } else {
                    Member::Absent
                };
            }
            level = at.next;
            hidden = at.hidden_next;
        }
        Member::NotKnown
    }

    /// What one type of a level has for `name`, and what it embeds.
    fn look(&self, (folder, ty): &(String, String), name: &str, from: &str, at: &mut Level<'a>) {
        let methods = self.methods(folder, ty, name, from);
        if !methods.is_empty() {
            at.found.push(Member::Methods(methods));
            return;
        }
        let Some((mut declared, mut path)) = self.declaration(folder, ty, from) else {
            at.hidden = true;
            return;
        };
        // `type A B` has the fields of a struct `B`, and the methods of an
        // interface `B`, but no method of another `B`.
        for _ in 0..DEPTH {
            let GoDecl::Named(under) = declared else {
                break;
            };
            match self.type_of(under, path) {
                Value::Of { folder, name: ty } => {
                    let Some(next) = self.declaration(&folder, &ty, from) else {
                        at.hidden = true;
                        return;
                    };
                    (declared, path) = next;
                    if matches!(declared, GoDecl::Interface { .. }) {
                        let methods = self.methods(&folder, &ty, name, from);
                        if !methods.is_empty() {
                            at.found.push(Member::Methods(methods));
                            return;
                        }
                    }
                }
                // A built-in type and a slice or map bring nothing.
                Value::Written(..) => return,
                Value::Outside | Value::OutsideGeneric => {
                    at.hidden |= matches!(under, GoType::Qualified { .. });
                    return;
                }
                Value::Unknown => {
                    at.hidden = true;
                    return;
                }
            }
        }
        let (embedded, interface) = match declared {
            GoDecl::Struct { fields, embedded } => {
                let field = fields
                    .iter()
                    .map(|(field, written)| (field.as_str(), written))
                    .chain(embedded.iter().map(|written| (base_name(written), written)))
                    .find(|(field, _)| *field == name);
                if let Some((_, written)) = field {
                    at.found.push(Member::Field(written.clone(), path));
                    return;
                }
                (embedded, false)
            }
            GoDecl::Interface { embedded } => (embedded, true),
            _ => {
                at.hidden = true;
                return;
            }
        };
        for written in embedded {
            match self.type_of(written, path) {
                Value::Of { folder, name } => {
                    let next = (folder, name);
                    // One interface embedded twice is one.
                    if !(interface && at.next.contains(&next)) {
                        at.next.push(next);
                    }
                }
                Value::Written(..) => {}
                Value::Outside | Value::OutsideGeneric | Value::Unknown => at.hidden_next = true,
            }
        }
    }

    /// The method rows `ty.name` of the folder, or those declared on an alias
    /// of the type, which Go gives to the type.
    fn methods(&self, folder: &str, ty: &str, name: &str, from: &str) -> Vec<&'a ResolveCandidate> {
        let mut rows = self.rows(true, &format!("{ty}.{name}"), folder, from);
        rows.retain(|(row, _)| row.symbol_kind == "Method");
        if rows.is_empty() {
            rows = self.rows(false, name, folder, from);
            rows.retain(|(row, _)| {
                row.symbol_kind == "Method"
                    && row
                        .qualified_name
                        .split_once('.')
                        .is_some_and(|(on, _)| self.stands_for(folder, on, ty, from))
            });
        }
        rows.into_iter().map(|(row, _)| row).collect()
    }

    /// Whether `alias` of the folder is an alias of its type `ty`.
    fn stands_for(&self, folder: &str, alias: &str, ty: &str, from: &str) -> bool {
        matches!(
            self.declaration(folder, alias, from),
            Some((GoDecl::Alias(_), _))
        ) && matches!(
            self.of_folder(folder, alias, from),
            Some(Value::Of { folder: of, name }) if of == folder && name == ty
        )
    }

    /// The result number `i` of functions; unknown when they differ.
    fn result(&self, rows: &[&ResolveCandidate], i: usize) -> Value {
        let mut found = rows.iter().map(|row| {
            match (
                self.index.go_facts.get(&row.symbol_id),
                self.index.path_of(row.file_id),
            ) {
                (Some(GoDecl::Func { results, .. }), Some(path)) => {
                    results.get(i).map(|written| (written, path))
                }
                _ => None,
            }
        });
        let Some(Some(first)) = found.next() else {
            return Value::Unknown;
        };
        if !found.all(|other| other.is_some_and(|other| self.same(first, other))) {
            return Value::Unknown;
        }
        self.type_of(first.0, first.1)
    }

    /// The function value that rows of functions are.
    fn function_value(&self, rows: &[&ResolveCandidate]) -> Value {
        let mut found = rows.iter().map(|row| {
            match (
                self.index.go_facts.get(&row.symbol_id),
                self.index.path_of(row.file_id),
            ) {
                (Some(GoDecl::Func { results, .. }), Some(path)) => Some((results, path)),
                _ => None,
            }
        });
        let Some(Some(first)) = found.next() else {
            return Value::Unknown;
        };
        if !found.all(|other| other.is_some_and(|other| self.same(first, other))) {
            return Value::Unknown;
        }
        Value::Written(GoType::Func(first.0.clone()), first.1.to_string())
    }

    /// A name of the package: a variable, a constant, a function or a type.
    fn package_name(&self, name: &str, folder: &str, from: &str, depth: usize) -> Value {
        let variables = self.named_rows(name, &["Variable", "Constant"], folder, from);
        if !variables.is_empty() {
            let mut found =
                variables.iter().map(
                    |(row, path)| match self.index.go_facts.get(&row.symbol_id) {
                        Some(GoDecl::Var(value)) => Some((value, *path)),
                        _ => None,
                    },
                );
            let Some(Some(first)) = found.next() else {
                return Value::Unknown;
            };
            if !found.all(|other| other.is_some_and(|other| self.same(first, other))) {
                return Value::Unknown;
            }
            return self.value(first.0, first.1, depth + 1);
        }
        let functions = self.named_rows(name, &["Function"], folder, from);
        if !functions.is_empty() {
            let rows: Vec<_> = functions.into_iter().map(|(row, _)| row).collect();
            return self.function_value(&rows);
        }
        // `T.Method(v)`
        self.of_folder(folder, name, from).unwrap_or(Value::Unknown)
    }

    /// `name(..)` of the folder: a function, a conversion or a variable.
    fn call(&self, name: &str, folder: &str, from: &str, i: usize, depth: usize) -> Value {
        let functions = self.named_rows(name, &["Function"], folder, from);
        if !functions.is_empty() {
            let rows: Vec<_> = functions.into_iter().map(|(row, _)| row).collect();
            return self.result(&rows, i);
        }
        if let Some(conversion) = self.of_folder(folder, name, from) {
            return if i == 0 { conversion } else { Value::Unknown };
        }
        if !self
            .named_rows(name, &["Variable"], folder, from)
            .is_empty()
        {
            let held = self.package_name(name, folder, from, depth);
            return self.invoke(held, i, from);
        }
        Value::Unknown
    }

    /// What a value is made of: that of `type A []T` is `[]T`.
    fn shape(&self, mut value: Value, from: &str) -> Value {
        for _ in 0..DEPTH {
            let Value::Of { folder, name } = &value else {
                return value;
            };
            let Some((GoDecl::Named(under), path)) = self.declaration(folder, name, from) else {
                return Value::Unknown;
            };
            value = self.type_of(under, path);
        }
        Value::Unknown
    }

    /// The result number `i` of a call of `value`, in the file `from`.
    fn invoke(&self, value: Value, i: usize, from: &str) -> Value {
        match value {
            Value::Written(GoType::Func(results), path) => results
                .get(i)
                .map_or(Value::Unknown, |written| self.type_of(written, &path)),
            Value::Of { .. } => {
                let shape = self.shape(value, from);
                match shape {
                    Value::Of { .. } => Value::Unknown,
                    other => self.invoke(other, i, from),
                }
            }
            // Also a function value from outside: `sync.OnceValue(..)`.
            _ => Value::Unknown,
        }
    }

    fn step(&self, value: Value, step: &GoStep, from: &str) -> Value {
        match (step, value) {
            // What a function from outside hands back is not known.
            (GoStep::Call(_), Value::Outside) => Value::Unknown,
            (_, Value::Outside) => Value::Outside,
            (_, Value::Unknown | Value::OutsideGeneric) => Value::Unknown,
            (GoStep::Field(name), Value::Of { folder, name: ty }) => {
                match self.member(&folder, &ty, name, from) {
                    Member::Field(written, path) => self.type_of(&written, path),
                    Member::Methods(rows) => self.function_value(&rows),
                    _ => Value::Unknown,
                }
            }
            (GoStep::Method(name, i), Value::Of { folder, name: ty }) => {
                match self.member(&folder, &ty, name, from) {
                    Member::Methods(rows) => self.result(&rows, *i),
                    Member::Field(written, path) => {
                        self.invoke(self.type_of(&written, path), *i, from)
                    }
                    _ => Value::Unknown,
                }
            }
            (GoStep::Elem | GoStep::Key, value) => {
                let Value::Written(shape, path) = self.shape(value, from) else {
                    return Value::Unknown;
                };
                let key = *step == GoStep::Key;
                match shape {
                    GoType::Slice(_) if key => Value::Outside,
                    GoType::Slice(element) | GoType::Chan(element) => self.type_of(&element, &path),
                    GoType::Map(of_key, element) => {
                        self.type_of(if key { &of_key } else { &element }, &path)
                    }
                    _ => Value::Unknown,
                }
            }
            (GoStep::Call(i), value) => self.invoke(value, *i, from),
            _ => Value::Unknown,
        }
    }

    /// What `expr`, written in the file `from`, gives.
    fn value(&self, expr: &GoExpr, from: &str, depth: usize) -> Value {
        if depth > DEPTH {
            return Value::Unknown;
        }
        let folder = folder_of(from);
        let mut value = match &expr.start {
            GoStart::Type(written) => self.type_of(written, from),
            GoStart::Package(name) => self.package_name(name, folder, from, depth),
            GoStart::Qualified { x, paths, name } => match self.imported(from, x, paths) {
                Some(Some(folder)) => self.package_name(name, &folder, "", depth),
                Some(None) => Value::Outside,
                None if self.outside(from, x, paths) => Value::Outside,
                // `x` is a name of the package after all.
                None => {
                    let held = self.package_name(x, folder, from, depth);
                    self.step(held, &GoStep::Field(name.clone()), from)
                }
            },
            GoStart::Call {
                name,
                dots,
                result,
                generic,
            } => {
                let mut found = self.call(name, folder, from, *result, depth);
                if matches!(found, Value::Unknown) && name.starts_with(char::is_uppercase) {
                    let dotted = dots.iter().filter_map(|path| self.go().folder(from, path));
                    for folder in dotted {
                        found = self.call(name, &folder, "", *result, depth);
                        if !matches!(found, Value::Unknown) {
                            break;
                        }
                    }
                }
                let unknown = matches!(found, Value::Unknown);
                // A function of a dot import from outside, unless it can hand
                // back a type of the project.
                let outside = unknown
                    && (BUILTIN_TYPES.contains(&name.as_str())
                        || (!*generic
                            && !dots.iter().any(|dot| HANDING_BACK.contains(&dot.as_str()))
                            && self.outside_by_dot_import(from, name, dots)));
                if outside { Value::Outside } else { found }
            }
            GoStart::QualifiedCall {
                x,
                paths,
                name,
                result,
                generic,
            } => match self.imported(from, x, paths) {
                Some(Some(folder)) => self.call(name, &folder, "", *result, depth),
                Some(None) if *generic || self.hands_back(from, x, paths) => Value::Unknown,
                Some(None) => Value::Outside,
                None if self.outside(from, x, paths) => {
                    if *generic {
                        Value::Unknown
                    } else {
                        Value::Outside
                    }
                }
                None => {
                    let held = self.package_name(x, folder, from, depth);
                    self.step(held, &GoStep::Method(name.clone(), *result), from)
                }
            },
        };
        for step in expr.steps.iter().take(DEPTH) {
            value = self.step(value, step, from);
        }
        value
    }
}

/// The name of an embedded field: that of its type.
fn base_name(written: &GoType) -> &str {
    match written {
        GoType::Name { name, .. } | GoType::Qualified { name, .. } => name,
        _ => "",
    }
}

/// The target of `value.name()` by the type of `value`, given as the JSON of
/// the receiver; `None` when that type is not known.
pub(super) fn typed_method(
    input: &ResolveInput<'_>,
    index: &ImportIndex,
    caller: &str,
    receiver: &str,
    name: &str,
) -> Option<ResolveResult> {
    let expr: GoExpr = serde_json::from_str(receiver).ok()?;
    let lookup = Lookup { input, index };
    let found = match lookup.value(&expr, caller, 0) {
        Value::Unknown => return None,
        Value::Outside | Value::OutsideGeneric | Value::Written(..) => unresolved(name),
        Value::Of { folder, name: ty } => match lookup.member(&folder, &ty, name, caller) {
            Member::Methods(rows) => {
                let targets = input
                    .candidates_by_bare_name
                    .get(name)
                    .map(Vec::as_slice)
                    .unwrap_or_default();
                let mut targets = input.callable(targets);
                targets.retain(|c| rows.iter().any(|row| row.symbol_id == c.symbol_id));
                // Several, as behind build tags: as for functions.
                one_of(input, name, targets)
            }
            Member::Ambiguous => ambiguous(name),
            Member::Field(..) | Member::NotKnown | Member::Absent => unresolved(name),
        },
    };
    Some(found)
}

/// The rule for a call whose receiver is not known: see [`TYPE_METHODS_FIRST`].
pub(super) fn prefer_type_methods(index: &ImportIndex, targets: &mut Vec<&ResolveCandidate>) {
    let of_interface = |c: &&ResolveCandidate| {
        matches!(
            index.go_facts.get(&c.symbol_id),
            Some(GoDecl::Func {
                interface: true,
                ..
            })
        )
    };
    if TYPE_METHODS_FIRST && !targets.iter().all(of_interface) {
        targets.retain(|c| !of_interface(c));
    }
}

#[cfg(test)]
#[path = "go_types_tests.rs"]
mod tests;
