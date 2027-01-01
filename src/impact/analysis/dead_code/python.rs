//! What of Python can run although no link says so (0909). All of it is
//! unknown, not used, as for the other targets of `load_implied_targets`.

use super::*;
use crate::index::languages::python::KEPT_BY_DECORATOR;
use crate::index::resolve::{
    Family, ImportIndex, Imports, file_facts, file_family, python_class_bases,
};

/// The methods of the data model and of the standard library that Python runs
/// by itself, as on `a + b`, on `with` or on a copy. A fixed list, as a name of
/// one's own such as `__mine__` is not run by anyone.
const RUN_BY_PYTHON: &[&str] = &[
    "__abs__",
    "__add__",
    "__aenter__",
    "__aexit__",
    "__aiter__",
    "__and__",
    "__anext__",
    "__await__",
    "__bool__",
    "__buffer__",
    "__bytes__",
    "__call__",
    "__ceil__",
    "__class_getitem__",
    "__complex__",
    "__contains__",
    "__copy__",
    "__deepcopy__",
    "__del__",
    "__delattr__",
    "__delete__",
    "__delitem__",
    "__dir__",
    "__divmod__",
    "__enter__",
    "__eq__",
    "__exit__",
    "__float__",
    "__floor__",
    "__floordiv__",
    "__format__",
    "__fspath__",
    "__ge__",
    "__get__",
    "__getattr__",
    "__getattribute__",
    "__getitem__",
    "__getnewargs__",
    "__getnewargs_ex__",
    "__getstate__",
    "__gt__",
    "__hash__",
    "__iadd__",
    "__iand__",
    "__ifloordiv__",
    "__ilshift__",
    "__imatmul__",
    "__imod__",
    "__imul__",
    "__index__",
    "__init__",
    "__init_subclass__",
    "__instancecheck__",
    "__int__",
    "__invert__",
    "__ior__",
    "__ipow__",
    "__irshift__",
    "__isub__",
    "__iter__",
    "__itruediv__",
    "__ixor__",
    "__le__",
    "__len__",
    "__length_hint__",
    "__lshift__",
    "__lt__",
    "__matmul__",
    "__missing__",
    "__mod__",
    "__mro_entries__",
    "__mul__",
    "__ne__",
    "__neg__",
    "__new__",
    "__next__",
    "__or__",
    "__pos__",
    "__post_init__",
    "__pow__",
    "__prepare__",
    "__radd__",
    "__rand__",
    "__rdivmod__",
    "__reduce__",
    "__reduce_ex__",
    "__release_buffer__",
    "__replace__",
    "__repr__",
    "__reversed__",
    "__rfloordiv__",
    "__rlshift__",
    "__rmatmul__",
    "__rmod__",
    "__rmul__",
    "__ror__",
    "__round__",
    "__rpow__",
    "__rrshift__",
    "__rshift__",
    "__rsub__",
    "__rtruediv__",
    "__rxor__",
    "__set__",
    "__set_name__",
    "__setattr__",
    "__setitem__",
    "__setstate__",
    "__sizeof__",
    "__str__",
    "__sub__",
    "__subclasscheck__",
    "__subclasshook__",
    "__truediv__",
    "__trunc__",
    "__xor__",
];

pub(super) fn run_by_python(name: &str) -> bool {
    RUN_BY_PYTHON.contains(&name)
}

/// A class, by its file and name.
type Class = (i64, String);

impl<'a> ConfidenceScorer<'a> {
    /// Functions and methods with a decorator that can call or keep them.
    pub(super) fn load_decorated_targets(&self) -> Result<Vec<i64>> {
        let conn = self.storage.get_connection();
        let mut stmt = conn
            .prepare(
                "SELECT ps.id, pf.file_path FROM project_symbols ps \
                 JOIN project_files pf ON ps.file_id = pf.id \
                 WHERE ps.symbol_kind IN ('Function', 'Method') \
                   AND instr(ps.metadata, ?1) > 0",
            )
            .into_diagnostic()?;
        let rows = stmt
            .query_map([format!("\"{KEPT_BY_DECORATOR}\"")], |row| {
                Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
            })
            .into_diagnostic()?;
        let mut targets = Vec::new();
        for row in rows {
            let (id, path) = row.into_diagnostic()?;
            if file_family(&path) == Some(Family::Python) {
                targets.push(id);
            }
        }
        Ok(targets)
    }

    /// Methods that override a method of a class above them which is used or
    /// is in `unknown`: a call of the one above can run them. `callees` are the
    /// linked calls. The classes above are all that the rows of the bases
    /// surely say, so one pass is enough.
    pub(super) fn load_override_targets(
        &self,
        callees: &HashMap<i64, Vec<i64>>,
        unknown: &HashSet<i64>,
    ) -> Result<HashSet<i64>> {
        let below = self.load_methods_below()?;
        let mut targets = HashSet::new();
        if below.is_empty() {
            return Ok(targets);
        }
        let conn = self.storage.get_connection();
        let mut stmt = conn
            .prepare(
                "SELECT callee_symbol_id FROM file_uses \
                 UNION SELECT id FROM project_symbols \
                 WHERE entrypoint_kind IN ('ENTRYPOINT', 'HANDLER', 'PUBLIC_API')",
            )
            .into_diagnostic()?;
        let mut used: HashSet<i64> = stmt
            .query_map([], |row| row.get::<_, i64>(0))
            .into_diagnostic()?
            .collect::<Result<HashSet<_>, _>>()
            .into_diagnostic()?;
        for (&caller, called) in callees {
            for &callee in called {
                // `super().run()` of a method below never runs another one
                // below, and a method that calls itself is not used by that.
                if caller != callee
                    && below
                        .get(&callee)
                        .is_some_and(|under| !under.contains(&caller))
                {
                    used.insert(callee);
                }
            }
        }
        for (above, under) in &below {
            if used.contains(above) || unknown.contains(above) {
                targets.extend(under);
            }
        }
        Ok(targets)
    }

    /// By the id of a method of Python, the methods of its name in the classes
    /// below its class. A private `__name` overrides nothing.
    fn load_methods_below(&self) -> Result<HashMap<i64, HashSet<i64>>> {
        let conn = self.storage.get_connection();
        let mut stmt = conn
            .prepare(
                "SELECT ps.id, ps.file_id, ps.symbol_name, ps.qualified_name, pf.file_path \
                 FROM project_symbols ps JOIN project_files pf ON ps.file_id = pf.id \
                 WHERE ps.symbol_kind = 'Method'",
            )
            .into_diagnostic()?;
        let rows = stmt
            .query_map([], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, Option<String>>(3)?,
                    row.get::<_, String>(4)?,
                ))
            })
            .into_diagnostic()?;
        let mut methods: HashMap<Class, HashMap<String, Vec<i64>>> = HashMap::new();
        for row in rows {
            let (id, file_id, name, qualified, path) = row.into_diagnostic()?;
            let private = name.starts_with("__") && !name.ends_with("__");
            if private || file_family(&path) != Some(Family::Python) {
                continue;
            }
            if let Some((class, _)) = qualified.as_deref().and_then(|q| q.rsplit_once('.')) {
                let own = methods.entry((file_id, class.to_string())).or_default();
                own.entry(name).or_default().push(id);
            }
        }
        let mut below: HashMap<i64, HashSet<i64>> = HashMap::new();
        if methods.is_empty() {
            return Ok(below);
        }
        let parents = self.load_python_parents()?;
        for (class, own) in &methods {
            let mut seen: HashSet<&Class> = HashSet::from([class]);
            let mut queue = vec![class];
            while let Some(next) = queue.pop() {
                for parent in parents.get(next).into_iter().flatten() {
                    if !seen.insert(parent) {
                        continue;
                    }
                    queue.push(parent);
                    let Some(above) = methods.get(parent) else {
                        continue;
                    };
                    for (name, ids) in own {
                        for &id in above.get(name).into_iter().flatten() {
                            below.entry(id).or_default().extend(ids);
                        }
                    }
                }
            }
        }
        Ok(below)
    }

    /// The classes of the project that are surely bases of each class of Python.
    fn load_python_parents(&self) -> Result<HashMap<Class, Vec<Class>>> {
        let conn = self.storage.get_connection();
        let mut stmt = conn
            .prepare("SELECT id, file_path FROM project_files WHERE parse_status != 'DELETED'")
            .into_diagnostic()?;
        let files: Vec<(i64, String)> = stmt
            .query_map([], |row| {
                Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
            })
            .into_diagnostic()?
            .collect::<Result<Vec<_>, _>>()
            .into_diagnostic()?;
        let python = || {
            files
                .iter()
                .filter(|(_, path)| file_family(path) == Some(Family::Python))
                .map(|(id, path)| (*id, path.as_str()))
        };
        let index = ImportIndex::new(self.repo_path, python());
        let bindings = crate::index::rows::load_all_file_bindings(conn)?;
        let imports = Imports {
            index: &index,
            bindings: &bindings,
        };
        let mut parents: HashMap<Class, Vec<Class>> = HashMap::new();
        for (class, base) in python_class_bases(imports, &file_facts(python())) {
            parents.entry(class).or_default().push(base);
        }
        Ok(parents)
    }
}
