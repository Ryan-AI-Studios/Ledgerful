//! Where a Java call goes (0870).
//!
//! Java writes its types. A type name is read as the Java language reads it,
//! and a method is looked for in that type and then in what it extends and
//! implements. Where a type of that chain is outside the project, or two
//! things fit, there is no link. No Java call is matched by its name alone.

use super::{
    Family, ImportIndex, ResolveCandidate, ResolveInput, ResolveResult, ambiguous, resolved,
    unresolved,
};
use crate::index::call_graph::{CallEdge, JAVA_EVIDENCE};
use crate::index::languages::java::facts::{
    IMPORT_BINDING, JavaCall, JavaTarget, JavaType, META_JAVA, PACKAGE_BINDING, STAR_BINDING,
    STATIC_BINDING, STATIC_STAR_BINDING, takes,
};
use std::collections::{BTreeMap, HashSet};

/// Raise when Java files of an older index must be read again.
pub(crate) const JAVA_FACTS_KEY: &str = "java_facts";
pub(crate) const JAVA_FACTS: &str = "1";

/// Types of `java.lang` that no import on demand can stand for.
const JAVA_LANG: [&str; 42] = [
    "Appendable",
    "AutoCloseable",
    "Boolean",
    "Byte",
    "CharSequence",
    "Character",
    "Class",
    "ClassLoader",
    "Cloneable",
    "Comparable",
    "Deprecated",
    "Double",
    "Enum",
    "Error",
    "Exception",
    "Float",
    "IllegalArgumentException",
    "IllegalStateException",
    "Integer",
    "InterruptedException",
    "Iterable",
    "Long",
    "Math",
    "Module",
    "NullPointerException",
    "Number",
    "Object",
    "Override",
    "Package",
    "Process",
    "ProcessBuilder",
    "Record",
    "Runnable",
    "Runtime",
    "RuntimeException",
    "Short",
    "String",
    "StringBuilder",
    "System",
    "Thread",
    "Throwable",
    "Void",
];

/// Interfaces of the Java library, by full name, with every method that they
/// have. A class that implements one can still not have another method from it.
const LIBRARY_INTERFACES: [(&str, &[&str]); 10] = [
    ("java.io.Closeable", &["close"]),
    ("java.io.Serializable", &[]),
    ("java.lang.AutoCloseable", &["close"]),
    ("java.lang.Cloneable", &[]),
    ("java.lang.Comparable", &["compareTo"]),
    (
        "java.lang.Iterable",
        &["forEach", "iterator", "spliterator"],
    ),
    ("java.lang.Runnable", &["run"]),
    (
        "java.util.Iterator",
        &["forEachRemaining", "hasNext", "next", "remove"],
    ),
    ("java.util.concurrent.Callable", &["call"]),
    ("java.util.function.Supplier", &["get"]),
];

/// Methods that every class has from `java.lang.Object`.
const OBJECT_METHODS: [&str; 9] = [
    "clone",
    "equals",
    "finalize",
    "getClass",
    "hashCode",
    "notify",
    "notifyAll",
    "toString",
    "wait",
];

/// Methods that every enum has beside those.
const ENUM_METHODS: [&str; 7] = [
    "compareTo",
    "describeConstable",
    "getDeclaringClass",
    "name",
    "ordinal",
    "valueOf",
    "values",
];

impl ImportIndex {
    /// `symbols` are `(symbol_id, metadata)` of all indexed symbols.
    pub(crate) fn read_java<'a>(
        &mut self,
        symbols: impl IntoIterator<Item = (i64, Option<&'a str>)>,
    ) {
        let key = format!("\"{META_JAVA}\"");
        self.java = symbols
            .into_iter()
            .filter_map(|(id, metadata)| {
                let metadata = metadata.filter(|m| m.contains(&key))?;
                let all: BTreeMap<String, String> = serde_json::from_str(metadata).ok()?;
                let facts = serde_json::from_str(all.get(META_JAVA)?).ok()?;
                Some((id, facts))
            })
            .collect();
    }
}

/// A type of the project.
#[derive(Clone, Copy)]
struct Type<'a> {
    row: &'a ResolveCandidate,
    facts: &'a JavaType,
}

/// What a type name means.
#[derive(Clone, Copy)]
enum Named<'a> {
    Type(Type<'a>),
    /// Surely a type from outside the project.
    Outside,
    /// One of [`LIBRARY_INTERFACES`], with its methods.
    Library(&'static [&'static str]),
    Ambiguous,
    /// Nothing of the project.
    Unknown,
}

/// Where a name is written.
struct Place {
    file: i64,
    /// The types around it, the innermost first.
    within: Vec<String>,
}

/// What a type and its supertypes have for a method name.
enum Member<'a> {
    Method(&'a ResolveCandidate),
    Ambiguous,
    /// It can come from outside the project.
    Outside,
    /// The name is there, for other numbers of arguments only.
    NoFit,
    Absent,
}

struct Lookup<'i, 'a> {
    input: &'i ResolveInput<'a>,
    index: &'a ImportIndex,
}

impl<'a> Lookup<'_, 'a> {
    /// The lines of a binding row of `file`.
    fn bound(&self, file: i64, key: &str) -> std::str::Lines<'a> {
        let rows = self
            .input
            .imports
            .and_then(|found| found.bindings.get(&file));
        rows.and_then(|rows| rows.get(key))
            .map(|row| row.source_path.as_str())
            .unwrap_or_default()
            .lines()
    }

    fn package(&self, file: i64) -> &'a str {
        self.bound(file, PACKAGE_BINDING).next().unwrap_or_default()
    }

    fn rows(&self, qualified: &str) -> &'a [ResolveCandidate] {
        // A top type of the unnamed package has its bare name only.
        let map = if qualified.contains('.') {
            self.input.candidates_by_qualified
        } else {
            self.input.candidates_by_bare_name
        };
        map.get(qualified).map(Vec::as_slice).unwrap_or_default()
    }

    /// The types with this qualified name.
    fn types(&self, qualified: &str) -> Vec<Type<'a>> {
        let index = self.index;
        self.rows(qualified)
            .iter()
            .filter(|row| {
                row.qualified_name == qualified
                    && matches!(row.symbol_kind.as_str(), "Class" | "Interface" | "Enum")
                    && self.input.family(row.file_id) == Some(Family::Java)
            })
            .filter_map(|row| {
                let facts = index.java.get(&row.symbol_id)?;
                Some(Type { row, facts })
            })
            .collect()
    }

    /// The type `qualified` of the file `file`.
    fn own_type(&self, qualified: &str, file: i64) -> Option<Type<'a>> {
        self.types(qualified)
            .into_iter()
            .find(|t| t.row.file_id == file)
    }

    /// Where the supertypes and field types of `t` are written: its file and
    /// the types around it, not `t` itself unless `inside`.
    fn place_of(&self, t: Type<'a>, inside: bool) -> Place {
        let file = t.row.file_id;
        let package = self.package(file);
        let mut name = t.row.qualified_name.as_str();
        let mut within = Vec::new();
        if inside {
            within.push(name.to_string());
        }
        while let Some((outer, _)) = name.rsplit_once('.') {
            if outer.len() <= package.len() {
                break;
            }
            within.push(outer.to_string());
            name = outer;
        }
        Place { file, within }
    }

    /// The direct supertypes of `t`: the superclass first.
    fn supertypes(&self, t: Type<'a>, busy: &mut HashSet<i64>) -> Vec<Named<'a>> {
        // `class A extends A.B` would go round.
        if !busy.insert(t.row.symbol_id) {
            return Vec::new();
        }
        let place = self.place_of(t, false);
        let written = std::iter::once(&t.facts.extends).chain(&t.facts.implements);
        let found = written
            .filter(|name| !name.is_empty())
            .map(|name| match self.named(&place, name, busy) {
                found @ (Named::Type(_) | Named::Ambiguous) => found,
                other => self.library(&place, name).map_or(other, Named::Library),
            })
            .collect();
        busy.remove(&t.row.symbol_id);
        found
    }

    /// The methods of the interface `written` of the Java library, when the
    /// file imports it by its name or it is one of `java.lang`.
    fn library(&self, place: &Place, written: &str) -> Option<&'static [&'static str]> {
        let single = format!("{IMPORT_BINDING}{written}");
        let imported = self.bound(place.file, &single).next();
        LIBRARY_INTERFACES
            .iter()
            .find(|(full, _)| match imported {
                Some(path) => path == *full,
                None => {
                    *full == written
                        || full
                            .strip_prefix("java.lang.")
                            .is_some_and(|n| n == written)
                }
            })
            .map(|(_, methods)| *methods)
    }

    /// The type `name` that `t` declares or inherits.
    fn member_type(&self, t: Type<'a>, name: &str, busy: &mut HashSet<i64>) -> Option<Named<'a>> {
        let start = t.row.symbol_id;
        let mut seen = HashSet::new();
        let mut level = vec![t];
        while !level.is_empty() {
            let mut found = Vec::new();
            let mut next = Vec::new();
            for t in level {
                if !seen.insert(t.row.symbol_id) {
                    continue;
                }
                let qualified = format!("{}.{name}", t.row.qualified_name);
                if let Some(own) = self.own_type(&qualified, t.row.file_id) {
                    // A private one is not inherited, and hides what is above it.
                    if !own.facts.private || t.row.symbol_id == start {
                        found.push(own);
                    }
                    continue;
                }
                for above in self.supertypes(t, busy) {
                    if let Named::Type(above) = above {
                        next.push(above);
                    }
                }
            }
            if !found.is_empty() {
                return Some(one(found));
            }
            level = next;
        }
        None
    }

    /// The type that the simple name `name` means at `place` (JLS 6.4.1 and
    /// 6.5.5).
    fn simple(&self, place: &Place, name: &str, busy: &mut HashSet<i64>) -> Named<'a> {
        for around in &place.within {
            let Some(t) = self.own_type(around, place.file) else {
                continue;
            };
            if let Some(found) = self.member_type(t, name, busy) {
                return found;
            }
            if t.row.symbol_name == name {
                return Named::Type(t);
            }
        }
        let package = self.package(place.file);
        let here = if package.is_empty() {
            name.to_string()
        } else {
            format!("{package}.{name}")
        };
        let same_package = self.types(&here);
        if let Some(own) = same_package.iter().find(|t| t.row.file_id == place.file) {
            return Named::Type(*own);
        }
        let single = format!("{IMPORT_BINDING}{name}");
        if let Some(path) = self.bound(place.file, &single).next() {
            let found = self.types(path);
            return if found.is_empty() {
                Named::Outside
            } else {
                one(found)
            };
        }
        // `import static a.B.Inner;` can bring a type as well.
        let fixed = format!("{STATIC_BINDING}{name}");
        let imported: Vec<Type<'a>> = self
            .bound(place.file, &fixed)
            .flat_map(|path| self.types(path))
            .collect();
        if !imported.is_empty() {
            return one(imported);
        }
        if !same_package.is_empty() {
            return one(same_package);
        }
        if JAVA_LANG.contains(&name) {
            return Named::Outside;
        }
        let starred: Vec<Type<'a>> = self
            .bound(place.file, STAR_BINDING)
            .chain(self.bound(place.file, STATIC_STAR_BINDING))
            .flat_map(|owner| self.types(&format!("{owner}.{name}")))
            .collect();
        one(starred)
    }

    /// The type that `written` means at `place`: `Outer.Inner` and a name in
    /// full too.
    fn named(&self, place: &Place, written: &str, busy: &mut HashSet<i64>) -> Named<'a> {
        let parts: Vec<&str> = written.split('.').collect();
        let Some(first) = parts.first() else {
            return Named::Unknown;
        };
        let mut found = self.simple(place, first, busy);
        let mut used = 1;
        while matches!(found, Named::Unknown) && used < parts.len() {
            used += 1;
            found = one(self.types(&parts[..used].join(".")));
        }
        for part in &parts[used..] {
            let Named::Type(t) = found else {
                break;
            };
            found = self.member_type(t, part, busy).unwrap_or(Named::Unknown);
        }
        found
    }

    /// The row of the method `name` that `t` declares.
    fn method_row(&self, t: Type<'a>, name: &str) -> Option<&'a ResolveCandidate> {
        self.rows(&format!("{}.{name}", t.row.qualified_name))
            .iter()
            .find(|row| row.file_id == t.row.file_id && row.symbol_kind == "Method")
    }

    fn found(&self, t: Type<'a>, name: &str) -> Member<'a> {
        self.method_row(t, name)
            .map_or(Member::Outside, Member::Method)
    }

    /// The method `name` for `args` arguments that `t` has: its own, then that
    /// of the nearest superclass, then that of an interface.
    fn member(&self, t: Type<'a>, name: &str, args: usize) -> Member<'a> {
        let mut busy = HashSet::new();
        let mut seen = HashSet::new();
        let mut named = false;
        let mut outside = false;
        let mut interfaces = Vec::new();
        let mut current = Some(t);
        while let Some(c) = current.take() {
            if !seen.insert(c.row.symbol_id) {
                break;
            }
            let inherited = c.row.symbol_id == t.row.symbol_id || !c.facts.own_only.contains(name);
            if let Some(arities) = c.facts.methods.get(name)
                && inherited
            {
                if takes(arities, args) {
                    return self.found(c, name);
                }
                named = true;
            }
            // The compiler or Lombok writes it here.
            if c.facts.open
                || (args == 0 && c.facts.generated.contains(name))
                || (c.facts.enumeration && ENUM_METHODS.contains(&name))
            {
                return Member::Outside;
            }
            let mut above = self.supertypes(c, &mut busy).into_iter();
            if !c.facts.extends.is_empty() {
                match above.next() {
                    Some(Named::Type(s)) => current = Some(s),
                    Some(Named::Ambiguous) => return Member::Ambiguous,
                    _ => outside = true,
                }
            }
            interfaces.extend(above);
        }
        // `Object` comes before every interface.
        if outside || (!t.facts.interface && OBJECT_METHODS.contains(&name)) {
            return Member::Outside;
        }
        let mut found: Vec<Type<'a>> = Vec::new();
        while let Some(next) = interfaces.pop() {
            let i = match next {
                Named::Type(i) => i,
                Named::Library(methods) if !methods.contains(&name) => continue,
                _ => {
                    outside = true;
                    continue;
                }
            };
            if !seen.insert(i.row.symbol_id) {
                continue;
            }
            if let Some(arities) = i.facts.methods.get(name)
                && !i.facts.own_only.contains(name)
            {
                if takes(arities, args) {
                    found.push(i);
                } else {
                    named = true;
                }
            }
            interfaces.extend(self.supertypes(i, &mut busy));
        }
        // An interface that another of them extends is overridden there.
        let mut overridden = HashSet::new();
        for i in &found {
            overridden.extend(self.above(*i, &mut busy));
        }
        found.retain(|i| !overridden.contains(&i.row.symbol_id));
        match found.as_slice() {
            [] if outside || OBJECT_METHODS.contains(&name) => Member::Outside,
            [] if named => Member::NoFit,
            [] => Member::Absent,
            [only] => self.found(*only, name),
            _ => Member::Ambiguous,
        }
    }

    /// Every type of the project that `t` extends or implements.
    fn above(&self, t: Type<'a>, busy: &mut HashSet<i64>) -> HashSet<i64> {
        let mut seen = HashSet::new();
        let mut open = vec![t];
        while let Some(t) = open.pop() {
            for s in self.supertypes(t, busy) {
                if let Named::Type(s) = s
                    && seen.insert(s.row.symbol_id)
                {
                    open.push(s);
                }
            }
        }
        seen
    }

    /// The field `name` that `t` declares or inherits, with the type that
    /// declares it; and whether a supertype of `t` is not of the project.
    fn field(&self, t: Type<'a>, name: &str) -> (Option<(Type<'a>, &'a str)>, bool) {
        let mut busy = HashSet::new();
        let mut seen = HashSet::new();
        let mut open = vec![t];
        let mut outside = false;
        // The last pushed is read first: the superclass before the interfaces.
        while let Some(c) = open.pop() {
            if !seen.insert(c.row.symbol_id) {
                continue;
            }
            if let Some(written) = c.facts.fields.get(name) {
                // A private one is not inherited, and hides what is above it.
                if c.row.symbol_id != t.row.symbol_id && c.facts.own_fields.contains(name) {
                    continue;
                }
                return (Some((c, written.as_str())), outside);
            }
            for s in self.supertypes(c, &mut busy).into_iter().rev() {
                match s {
                    Named::Type(s) => open.push(s),
                    Named::Library(_) => {}
                    _ => outside = true,
                }
            }
        }
        (None, outside)
    }

    /// The method that `call` names on the type `t`.
    fn of_type(&self, stored: &str, call: &JavaCall, t: Option<Type<'a>>) -> ResolveResult {
        match t.map(|t| self.member(t, &call.name, call.args)) {
            Some(Member::Method(row)) => resolved(row),
            Some(Member::Ambiguous) => ambiguous(stored),
            _ => unresolved(stored),
        }
    }

    /// `name()` on a value of the type that `written` means at `place`.
    fn on(&self, stored: &str, call: &JavaCall, place: &Place, written: &str) -> ResolveResult {
        match self.named(place, written, &mut HashSet::new()) {
            Named::Type(t) => self.of_type(stored, call, Some(t)),
            Named::Ambiguous => ambiguous(stored),
            _ => unresolved(stored),
        }
    }

    /// `name()`: of the types around, the innermost that has the name; then a
    /// static import.
    fn plain(&self, stored: &str, call: &JavaCall, place: &Place) -> ResolveResult {
        for around in &place.within {
            let Some(t) = self.own_type(around, place.file) else {
                return unresolved(stored);
            };
            match self.member(t, &call.name, call.args) {
                Member::Absent => {}
                Member::Method(row) => return resolved(row),
                Member::Ambiguous => return ambiguous(stored),
                Member::Outside | Member::NoFit => return unresolved(stored),
            }
        }
        let fixed = format!("{STATIC_BINDING}{}", call.name);
        let mut owners: Vec<&str> = self
            .bound(place.file, &fixed)
            .filter_map(|path| Some(path.rsplit_once('.')?.0))
            .collect();
        // A single import goes before those on demand.
        if owners.is_empty() {
            owners = self.bound(place.file, STATIC_STAR_BINDING).collect();
        }
        let mut found: Vec<&ResolveCandidate> = Vec::new();
        for owner in owners {
            match one(self.types(owner)) {
                Named::Type(t) => match self.member(t, &call.name, call.args) {
                    Member::Method(row) => found.push(row),
                    Member::Ambiguous => return ambiguous(stored),
                    _ => {}
                },
                Named::Ambiguous => return ambiguous(stored),
                Named::Outside | Named::Library(_) | Named::Unknown => {}
            }
        }
        found.sort_unstable_by_key(|row| row.symbol_id);
        found.dedup_by_key(|row| row.symbol_id);
        match found.as_slice() {
            [] => unresolved(stored),
            [only] => resolved(only),
            _ => ambiguous(stored),
        }
    }

    /// `a.name()`, where `a` is no variable of a method: a field of the types
    /// around, else a type.
    fn path(&self, stored: &str, call: &JavaCall, place: &Place, path: &str) -> ResolveResult {
        let first = path.split('.').next().unwrap_or_default();
        let mut hidden = false;
        for around in &place.within {
            let Some(t) = self.own_type(around, place.file) else {
                return unresolved(stored);
            };
            let (field, outside) = self.field(t, first);
            if let Some((owner, written)) = field {
                // A field of a field is not followed, and an unknown supertype
                // of an inner type can hide an outer field.
                if first != path || written.is_empty() || hidden {
                    return unresolved(stored);
                }
                return self.on(stored, call, &self.place_of(owner, true), written);
            }
            hidden |= outside;
        }
        // A field that `import static` brings in is a variable too.
        let fixed = format!("{STATIC_BINDING}{first}");
        if self
            .bound(place.file, &fixed)
            .any(|import| self.types(import).is_empty())
        {
            return unresolved(stored);
        }
        self.on(stored, call, place, path)
    }

    /// The type around whose simple name is `name`.
    fn around(&self, place: &Place, name: &str) -> Option<Type<'a>> {
        place
            .within
            .iter()
            .filter_map(|around| self.own_type(around, place.file))
            .find(|t| t.row.symbol_name == name)
    }

    /// `super.name()` in `t`.
    fn above_member(&self, stored: &str, call: &JavaCall, t: Type<'a>) -> ResolveResult {
        if t.facts.extends.is_empty() {
            return unresolved(stored);
        }
        match self.supertypes(t, &mut HashSet::new()).first() {
            Some(Named::Type(s)) => self.of_type(stored, call, Some(*s)),
            Some(Named::Ambiguous) => ambiguous(stored),
            _ => unresolved(stored),
        }
    }

    fn target(&self, stored: &str, call: &JavaCall, place: &Place) -> ResolveResult {
        let innermost = place
            .within
            .first()
            .and_then(|around| self.own_type(around, place.file));
        match &call.target {
            JavaTarget::Plain => self.plain(stored, call, place),
            JavaTarget::This => self.of_type(stored, call, innermost),
            JavaTarget::Super => match innermost {
                Some(t) => self.above_member(stored, call, t),
                None => unresolved(stored),
            },
            JavaTarget::OuterThis(name) => self.of_type(stored, call, self.around(place, name)),
            JavaTarget::QualifiedSuper(name) => match self.around(place, name) {
                Some(t) => self.above_member(stored, call, t),
                None => self.on(stored, call, place, name),
            },
            JavaTarget::Written(written) => self.on(stored, call, place, written),
            JavaTarget::Name(path) => self.path(stored, call, place, path),
            JavaTarget::Field(name) => match innermost.and_then(|t| self.field(t, name).0) {
                Some((owner, written)) if !written.is_empty() => {
                    self.on(stored, call, &self.place_of(owner, true), written)
                }
                _ => unresolved(stored),
            },
            // A class with no written constructor has no row to call.
            JavaTarget::New(written) => match self.named(place, written, &mut HashSet::new()) {
                Named::Type(t) => match self.method_row(t, &call.name) {
                    Some(row) => resolved(row),
                    None => unresolved(stored),
                },
                Named::Ambiguous => ambiguous(stored),
                Named::Outside | Named::Library(_) | Named::Unknown => unresolved(stored),
            },
            JavaTarget::Unknown => unresolved(stored),
        }
    }
}

/// The only type, or `Ambiguous`; `Unknown` for none.
fn one(found: Vec<Type<'_>>) -> Named<'_> {
    match found.as_slice() {
        [] => Named::Unknown,
        [first, rest @ ..] if rest.iter().all(|t| t.row.symbol_id == first.row.symbol_id) => {
            Named::Type(*first)
        }
        _ => Named::Ambiguous,
    }
}

/// The target of a Java call; `None` for a call of another language.
pub(crate) fn resolve_java(input: &ResolveInput<'_>, call: &CallEdge) -> Option<ResolveResult> {
    if input.family(input.caller_file_id) != Some(Family::Java) {
        return None;
    }
    let stored = input.callee_name;
    let facts = call
        .evidence
        .split_once(JAVA_EVIDENCE)
        .and_then(|(_, facts)| serde_json::from_str::<JavaCall>(facts).ok());
    let (Some(facts), Some(imports)) = (facts, input.imports) else {
        return Some(unresolved(stored));
    };
    let lookup = Lookup {
        input,
        index: imports.index,
    };
    let place = Place {
        file: input.caller_file_id,
        within: facts.within.clone(),
    };
    Some(lookup.target(stored, &facts, &place))
}

#[cfg(test)]
#[path = "java_tests.rs"]
mod tests;
