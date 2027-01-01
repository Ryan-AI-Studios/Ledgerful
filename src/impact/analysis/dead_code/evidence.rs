use super::python::run_by_python;
use super::*;
use crate::index::call_facts::LOOSE_CALLS;
use crate::index::resolve::{Family, c_definitions, file_family};
use crate::index::unnamed_tests;

impl<'a> ConfidenceScorer<'a> {
    // ------------------------------------------------------------------
    // Reachability
    // ------------------------------------------------------------------

    pub(super) fn reachability_score(
        &self,
        symbol: &Symbol,
        file_path: &Path,
    ) -> Result<Option<f64>> {
        if !crate::index::resolve::is_callable_kind(symbol.kind.as_str()) {
            return Ok(None);
        }

        let symbol_id = match self.find_symbol_id(symbol, file_path) {
            Ok(Some(id)) => id,
            Ok(None) => return Ok(None),
            Err(e) => {
                warn!("Symbol id lookup failed for {}: {}", symbol.name, e);
                return Ok(None);
            }
        };

        if !self.repo_has_entrypoints()? {
            return Ok(None);
        }

        let Some(ext) = path_file_extension(file_path) else {
            return Ok(None);
        };
        if !self.extensions_with_resolved_edges()?.contains(&ext) {
            return Ok(None);
        }

        let reachable = match self.precomputed_reachable_symbols {
            Some(ref cache) => Ok(cache.contains(&symbol_id)),
            None => self.is_reachable(symbol_id),
        };

        match reachable {
            Ok(true) => Ok(Some(0.0)),
            Ok(false) => self.unreachable_or_unknown_call(symbol, symbol_id, file_path),
            Err(e) => {
                warn!("Reachability query failed for {}: {}", symbol.name, e);
                Ok(None)
            }
        }
    }

    /// Whether the row only declares a C or C++ function whose definition is
    /// used (0868): the calls go to the definition, so the declaration has none.
    pub(super) fn declares_used_function(&self, symbol: &Symbol, file_path: &Path) -> Result<bool> {
        if file_family(&file_path.to_string_lossy()) != Some(Family::C) {
            return Ok(false);
        }
        let Some(symbol_id) = self.find_symbol_id(symbol, file_path)? else {
            return Ok(false);
        };
        if let Some(ids) = self.used_c_declarations.borrow().as_ref() {
            return Ok(ids.contains(&symbol_id));
        }
        let loaded: HashSet<i64> = c_definitions(self.storage.get_connection())?
            .into_iter()
            .filter(|pair| pair.used)
            .map(|pair| pair.declaration)
            .collect();
        let hit = loaded.contains(&symbol_id);
        *self.used_c_declarations.borrow_mut() = Some(loaded);
        Ok(hit)
    }

    /// A method that an unbound call may reach is unknown, not dead (lock 4,
    /// 0739), and so is what such a method calls. So are the targets of
    /// [`Self::load_implied_targets`]. Query `Err` keeps unreachable
    /// (do not convert a broken lookup into unknown).
    fn unreachable_or_unknown_call(
        &self,
        symbol: &Symbol,
        symbol_id: i64,
        file_path: &Path,
    ) -> Result<Option<f64>> {
        let unknown = self
            .has_unbound_call_by_name(symbol, file_path)
            .and_then(|by_name| Ok(by_name || self.is_called_below_unknown(symbol_id)?));
        match unknown {
            Ok(true) => Ok(None),
            Ok(false) => Ok(Some(1.0)),
            Err(e) => {
                warn!("Unbound call lookup failed for {}: {}", symbol.name, e);
                Ok(Some(1.0))
            }
        }
    }

    /// True when `symbol_id` is in [`Self::load_called_below_unknown`].
    fn is_called_below_unknown(&self, symbol_id: i64) -> Result<bool> {
        if let Some(ids) = self.called_below_unknown.borrow().as_ref() {
            return Ok(ids.contains(&symbol_id));
        }
        let loaded = self.load_called_below_unknown()?;
        let hit = loaded.contains(&symbol_id);
        *self.called_below_unknown.borrow_mut() = Some(loaded);
        Ok(hit)
    }

    /// The implied targets, and every symbol that is called, directly or not,
    /// by one of them or by a method for which
    /// [`Self::has_unbound_call_by_name`] holds. One pass over the edges.
    fn load_called_below_unknown(&self) -> Result<HashSet<i64>> {
        self.ensure_unbound_call_names()?;
        let callees = self.load_callees()?;
        let mut unknown = self.load_implied_targets(&callees)?;
        let mut queue: Vec<i64> = unknown.iter().copied().collect();
        let names = self.unbound_call_names.borrow();
        if let Some(names) = names.as_ref().filter(|names| !names.is_empty()) {
            let conn = self.storage.get_connection();
            let mut stmt = conn
                .prepare(
                    "SELECT ps.id, ps.symbol_name FROM project_symbols ps \
                     JOIN project_files pf ON ps.file_id = pf.id \
                     WHERE ps.symbol_kind IN ('Function', 'Method') \
                       AND ((pf.file_path LIKE '%.rs' AND instr(ps.qualified_name, '.') > 0) \
                         OR instr(ps.metadata, '\"impl_trait\"') > 0)",
                )
                .into_diagnostic()?;
            let rows = stmt
                .query_map([], |row| {
                    Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
                })
                .into_diagnostic()?;
            for row in rows {
                let (id, name) = row.into_diagnostic()?;
                if names.contains(&name) {
                    queue.push(id);
                }
            }
        }
        while let Some(id) = queue.pop() {
            for &callee in callees.get(&id).into_iter().flatten() {
                if unknown.insert(callee) {
                    queue.push(callee);
                }
            }
        }
        Ok(unknown)
    }

    /// Symbols that can run although no edge says so. `callees` are the linked
    /// calls.
    fn load_implied_targets(&self, callees: &HashMap<i64, Vec<i64>>) -> Result<HashSet<i64>> {
        let mut targets = self.load_trait_impl_targets()?;
        targets.extend(self.load_foreign_targets()?);
        targets.extend(self.load_plain_call_targets()?);
        targets.extend(self.load_open_method_targets()?);
        targets.extend(self.load_decorated_targets()?);
        // Last, as it asks whether a method above is one of these.
        let below = self.load_override_targets(callees, &targets)?;
        targets.extend(below);
        Ok(targets)
    }

    /// Methods of scripts with the name of an unlinked `x.name()` in a script:
    /// nothing says what `x` is, so it can be this one (0818). The same for
    /// Python, and its methods that Python runs by itself (0909).
    fn load_open_method_targets(&self) -> Result<HashSet<i64>> {
        let conn = self.storage.get_connection();
        let mut script = HashSet::new();
        let mut python = HashSet::new();
        let mut stmt = conn
            .prepare(
                "SELECT DISTINCT e.unresolved_callee, pf.file_path FROM structural_edges e \
                 JOIN project_files pf ON e.caller_file_id = pf.id \
                 WHERE e.unresolved_callee IS NOT NULL AND e.call_kind = 'METHOD_CALL' \
                   AND e.resolution_status IN ('AMBIGUOUS', 'UNRESOLVED', 'CAPPED')",
            )
            .into_diagnostic()?;
        let rows = stmt
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .into_diagnostic()?;
        for row in rows {
            let (callee, path) = row.into_diagnostic()?;
            let names = match file_family(&path) {
                Some(Family::Script) => &mut script,
                Some(Family::Python) => &mut python,
                _ => continue,
            };
            if let Some(name) = callee.rsplit('.').next() {
                names.insert(name.to_string());
            }
        }
        // Outside a function there is no edge, whether it is linked or not.
        let mut stmt = conn
            .prepare(
                "SELECT b.source_path, pf.file_path FROM file_bindings b \
                 JOIN project_files pf ON b.file_id = pf.id WHERE b.bound_name = ?1",
            )
            .into_diagnostic()?;
        let rows = stmt
            .query_map([LOOSE_CALLS], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .into_diagnostic()?;
        for row in rows {
            let (called, path) = row.into_diagnostic()?;
            let names = match file_family(&path) {
                Some(Family::Script) => &mut script,
                Some(Family::Python) => &mut python,
                _ => continue,
            };
            names.extend(called.lines().map(str::to_string));
        }
        let mut targets = HashSet::new();
        let mut stmt = conn
            .prepare(
                "SELECT ps.id, ps.symbol_name, pf.file_path, ps.symbol_kind = 'Method' \
                 FROM project_symbols ps JOIN project_files pf ON ps.file_id = pf.id \
                 WHERE ps.symbol_kind = 'Method' \
                    OR (ps.symbol_kind = 'Function' \
                        AND ps.symbol_name IN ('__getattr__', '__dir__'))",
            )
            .into_diagnostic()?;
        let rows = stmt
            .query_map([], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, bool>(3)?,
                ))
            })
            .into_diagnostic()?;
        for row in rows {
            let (id, name, path, method) = row.into_diagnostic()?;
            let open = match file_family(&path) {
                Some(Family::Script) => method && script.contains(&name),
                // Python also asks a module for these two names.
                Some(Family::Python) => !method || python.contains(&name) || run_by_python(&name),
                _ => false,
            };
            if open {
                targets.insert(id);
            }
        }
        Ok(targets)
    }

    /// Free Rust functions that an unlinked plain Rust call names. The name is
    /// mostly a closure, but `include!` or an import that a macro writes can
    /// make it this function.
    fn load_plain_call_targets(&self) -> Result<HashSet<i64>> {
        let conn = self.storage.get_connection();
        let mut stmt = conn
            .prepare(
                "SELECT ps.id FROM project_symbols ps \
                 JOIN project_files pf ON ps.file_id = pf.id \
                 WHERE ps.symbol_kind = 'Function' AND pf.file_path LIKE '%.rs' \
                   AND instr(COALESCE(ps.qualified_name, ''), '.') = 0 \
                   AND ps.symbol_name IN ( \
                     SELECT e.unresolved_callee FROM structural_edges e \
                     JOIN project_files cf ON e.caller_file_id = cf.id \
                     WHERE e.unresolved_callee IS NOT NULL \
                       AND e.call_kind IN ('DIRECT', 'DYNAMIC') \
                       AND e.resolution_status IN ('AMBIGUOUS', 'UNRESOLVED', 'CAPPED') \
                       AND cf.file_path LIKE '%.rs')",
            )
            .into_diagnostic()?;
        stmt.query_map([], |row| row.get::<_, i64>(0))
            .into_diagnostic()?
            .collect::<Result<HashSet<_>, _>>()
            .into_diagnostic()
    }

    /// The implementations of a project trait's method that is called or is an
    /// entry point, and every `Drop::drop`, which the compiler calls.
    fn load_trait_impl_targets(&self) -> Result<HashSet<i64>> {
        let conn = self.storage.get_connection();
        let mut stmt = conn
            .prepare(
                "SELECT DISTINCT t.symbol_name, d.symbol_name FROM project_symbols t \
                 JOIN project_symbols d ON d.file_id = t.file_id \
                  AND d.qualified_name = t.symbol_name || '.' || d.symbol_name \
                 WHERE t.symbol_kind = 'Trait' AND d.symbol_kind = 'Method' \
                   AND (d.entrypoint_kind IN ('ENTRYPOINT', 'HANDLER', 'PUBLIC_API') \
                     OR EXISTS (SELECT 1 FROM structural_edges e \
                                WHERE e.callee_symbol_id = d.id) \
                     OR EXISTS (SELECT 1 FROM file_uses u \
                                WHERE u.callee_symbol_id = d.id))",
            )
            .into_diagnostic()?;
        let called: HashSet<(String, String)> = stmt
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .into_diagnostic()?
            .collect::<Result<HashSet<_>, _>>()
            .into_diagnostic()?;

        let mut stmt = conn
            .prepare(
                "SELECT id, symbol_name, metadata FROM project_symbols \
                 WHERE instr(metadata, '\"impl_trait\"') > 0",
            )
            .into_diagnostic()?;
        let rows = stmt
            .query_map([], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            })
            .into_diagnostic()?;
        let mut targets = HashSet::new();
        for row in rows {
            let (id, name, metadata) = row.into_diagnostic()?;
            let Ok(metadata) = serde_json::from_str::<serde_json::Value>(&metadata) else {
                continue;
            };
            let Some(trait_name) = metadata.get("impl_trait").and_then(|v| v.as_str()) else {
                continue;
            };
            let dropped = trait_name == "Drop" && name == "drop";
            if dropped || called.contains(&(trait_name.to_string(), name)) {
                targets.insert(id);
            }
        }
        Ok(targets)
    }

    /// Callables that an `AMBIGUOUS` plain call of another language names,
    /// where one side is C or C++: it can be a foreign function call.
    fn load_foreign_targets(&self) -> Result<HashSet<i64>> {
        let conn = self.storage.get_connection();
        let mut stmt = conn
            .prepare(
                "SELECT DISTINCT e.unresolved_callee, pf.file_path FROM structural_edges e \
                 JOIN project_files pf ON e.caller_file_id = pf.id \
                 WHERE e.unresolved_callee IS NOT NULL \
                   AND e.resolution_status = 'AMBIGUOUS' AND e.call_kind = 'DIRECT'",
            )
            .into_diagnostic()?;
        let rows = stmt
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .into_diagnostic()?;
        let mut from_c = HashSet::new();
        let mut from_others = HashSet::new();
        for row in rows {
            let (name, path) = row.into_diagnostic()?;
            match file_family(&path) {
                Some(Family::C) => from_c.insert(name),
                Some(_) => from_others.insert(name),
                None => false,
            };
        }
        let mut targets = HashSet::new();
        if from_c.is_empty() && from_others.is_empty() {
            return Ok(targets);
        }
        let mut stmt = conn
            .prepare(
                "SELECT ps.id, ps.symbol_name, pf.file_path FROM project_symbols ps \
                 JOIN project_files pf ON ps.file_id = pf.id \
                 WHERE ps.symbol_kind IN ('Function', 'Method')",
            )
            .into_diagnostic()?;
        let rows = stmt
            .query_map([], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            })
            .into_diagnostic()?;
        for row in rows {
            let (id, name, path) = row.into_diagnostic()?;
            let names = match file_family(&path) {
                Some(Family::C) => &from_others,
                Some(_) => &from_c,
                None => continue,
            };
            if names.contains(&name) {
                targets.insert(id);
            }
        }
        Ok(targets)
    }

    /// Callee ids by caller id, for every bound edge.
    fn load_callees(&self) -> Result<HashMap<i64, Vec<i64>>> {
        let conn = self.storage.get_connection();
        let mut stmt = conn
            .prepare("SELECT caller_symbol_id, callee_symbol_id FROM structural_edges WHERE callee_symbol_id IS NOT NULL")
            .into_diagnostic()?;
        let rows = stmt
            .query_map([], |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)))
            .into_diagnostic()?;
        let mut callees: HashMap<i64, Vec<i64>> = HashMap::new();
        for row in rows {
            let (caller, callee) = row.into_diagnostic()?;
            callees.entry(caller).or_default().push(callee);
        }
        Ok(callees)
    }

    /// Only for methods of trait impls and Rust methods (`Type.name`). A free
    /// Rust function cannot be called as `x.name()`.
    pub(super) fn has_unbound_call_by_name(
        &self,
        symbol: &Symbol,
        file_path: &Path,
    ) -> Result<bool> {
        let rust_method = path_file_extension(file_path).as_deref() == Some("rs")
            && symbol
                .qualified_name
                .as_deref()
                .is_some_and(|q| q.contains('.'));
        if !rust_method && !symbol.metadata.contains_key("impl_trait") {
            return Ok(false);
        }
        self.ensure_unbound_call_names()?;
        let names = self.unbound_call_names.borrow();
        Ok(names
            .as_ref()
            .is_some_and(|names| names.contains(&symbol.name)))
    }

    fn ensure_unbound_call_names(&self) -> Result<()> {
        if self.unbound_call_names.borrow().is_none() {
            let loaded = self.load_unbound_call_names()?;
            *self.unbound_call_names.borrow_mut() = Some(loaded);
        }
        Ok(())
    }

    fn load_unbound_call_names(&self) -> Result<HashSet<String>> {
        let conn = self.storage.get_connection();
        let mut stmt = conn
            .prepare(
                "SELECT DISTINCT unresolved_callee FROM structural_edges \
                 WHERE unresolved_callee IS NOT NULL \
                   AND resolution_status IN ('AMBIGUOUS', 'UNRESOLVED', 'CAPPED') \
                   AND (call_kind IN ('METHOD_CALL', 'TRAIT_DISPATCH', 'DYNAMIC') \
                        OR (call_kind = 'DIRECT' \
                            AND (unresolved_callee GLOB 'Self.*' OR unresolved_callee GLOB '<*')))",
            )
            .into_diagnostic()?;
        let rows = stmt
            .query_map([], |row| row.get::<_, String>(0))
            .into_diagnostic()?;
        let mut names = HashSet::new();
        for row in rows {
            let name = row.into_diagnostic()?;
            // `Self::name`, `Self::Assoc::name` and `<T as Trait>::name` may
            // reach a method `name`.
            let method = match name.rsplit_once('.') {
                Some((path, method))
                    if path == "Self" || path.starts_with("Self.") || path.starts_with('<') =>
                {
                    method.to_string()
                }
                _ => name,
            };
            names.insert(method);
        }
        Ok(names)
    }

    /// The SQLite edges, as `dead-code` reads them. The Cozo graph is not
    /// asked: it is rebuilt less often and would call live code dead.
    fn is_reachable(&self, symbol_id: i64) -> Result<bool> {
        if let Some(ids) = self.loaded_reachable.borrow().as_ref() {
            return Ok(ids.contains(&symbol_id));
        }
        let loaded = self.precompute_reachability()?;
        let hit = loaded.contains(&symbol_id);
        *self.loaded_reachable.borrow_mut() = Some(loaded);
        Ok(hit)
    }

    pub(super) fn precompute_reachability(&self) -> Result<HashSet<i64>> {
        let conn = self.storage.get_connection();

        let mut stmt = conn
            .prepare(
                "SELECT id FROM project_symbols WHERE entrypoint_kind IN ('ENTRYPOINT', 'HANDLER', 'PUBLIC_API')"
            )
            .into_diagnostic()?;
        let entrypoint_ids: HashSet<i64> = stmt
            .query_map([], |row| row.get::<_, i64>(0))
            .into_diagnostic()?
            .collect::<Result<Vec<_>, _>>()
            .into_diagnostic()?
            .into_iter()
            .collect();
        drop(stmt);

        // What a file uses outside any function runs when the file does (0798).
        let mut stmt = conn
            .prepare("SELECT callee_symbol_id FROM file_uses")
            .into_diagnostic()?;
        let used_by_files: HashSet<i64> = stmt
            .query_map([], |row| row.get::<_, i64>(0))
            .into_diagnostic()?
            .collect::<Result<HashSet<_>, _>>()
            .into_diagnostic()?;
        drop(stmt);

        let adj = self.load_callees()?;

        let mut visited: HashSet<i64> = HashSet::new();
        let mut queue: Vec<i64> = entrypoint_ids.union(&used_by_files).copied().collect();
        for &id in &queue {
            visited.insert(id);
        }

        let mut idx = 0;
        while idx < queue.len() {
            let current = queue[idx];
            idx += 1;
            if let Some(neighbors) = adj.get(&current) {
                for &neighbor in neighbors {
                    if visited.insert(neighbor) {
                        queue.push(neighbor);
                    }
                }
            }
        }

        Ok(visited)
    }

    pub(super) fn find_symbol_id(&self, symbol: &Symbol, file_path: &Path) -> Result<Option<i64>> {
        if let Some(ref cache) = self.precomputed_symbol_ids {
            let key = (
                file_path.to_string_lossy().to_string(),
                symbol.name.clone(),
                symbol.kind.as_str().to_string(),
            );
            return Ok(cache
                .get(&key)
                .and_then(|candidates| resolve_symbol_id(candidates, symbol)));
        }

        let conn = self.storage.get_connection();
        let mut stmt = conn
            .prepare(
                "SELECT ps.qualified_name, ps.line_start, ps.byte_start, ps.id FROM project_symbols ps\n                 JOIN project_files pf ON ps.file_id = pf.id\n                 WHERE pf.file_path = ?1 AND ps.symbol_name = ?2 AND ps.symbol_kind = ?3",
            )
            .into_diagnostic()?;
        let rows = stmt
            .query_map(
                [
                    file_path.to_string_lossy().as_ref(),
                    symbol.name.as_str(),
                    symbol.kind.as_str(),
                ],
                |row| {
                    Ok(SymbolIdCandidate {
                        qualified_name: row.get(0)?,
                        line_start: row.get(1)?,
                        byte_start: row.get(2)?,
                        id: row.get(3)?,
                    })
                },
            )
            .into_diagnostic()?;
        let mut candidates = Vec::new();
        for row in rows {
            candidates.push(row.into_diagnostic()?);
        }
        Ok(resolve_symbol_id(&candidates, symbol))
    }

    /// All symbol ids, keyed by (path, simple name, kind) with every row
    /// kept, so same-named symbols in one file never overwrite each other
    /// (0619; see `resolve_symbol_id`).
    pub(super) fn precompute_symbol_ids(&self) -> Result<SymbolIdMap> {
        let conn = self.storage.get_connection();
        let mut map: SymbolIdMap = HashMap::new();
        let mut stmt = conn
            .prepare(
                "SELECT pf.file_path, ps.symbol_name, ps.symbol_kind, ps.qualified_name, \
                        ps.line_start, ps.byte_start, ps.id \
             FROM project_symbols ps JOIN project_files pf ON ps.file_id = pf.id",
            )
            .into_diagnostic()?;
        let rows = stmt
            .query_map([], |row| {
                Ok((
                    (
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                    ),
                    SymbolIdCandidate {
                        qualified_name: row.get(3)?,
                        line_start: row.get(4)?,
                        byte_start: row.get(5)?,
                        id: row.get(6)?,
                    },
                ))
            })
            .into_diagnostic()?;
        for row in rows {
            let (key, candidate) = row.into_diagnostic()?;
            map.entry(key).or_default().push(candidate);
        }
        Ok(map)
    }

    // ------------------------------------------------------------------
    // Git Activity
    // ------------------------------------------------------------------

    /// Walks commit history once and records the most recent commit that
    /// touched each file, instead of the old per-file approach that
    /// re-walked up to 1000 commits independently for every distinct file
    /// (CG-F15: this was the dominant cost on repos with many files and a
    /// deep history -- the per-file `RefCell` cache only avoided *repeated*
    /// lookups of the same file within a run, not the cross-file cost).
    pub(super) fn precompute_git_activity(&self) -> Result<GitActivityIndex> {
        let unavailable = || GitActivityIndex {
            last_touched_days: HashMap::new(),
            repo_available: false,
        };

        let repo = match gix::discover(self.repo_path) {
            Ok(discovered) => gix::open(discovered.path()),
            Err(_) => return Ok(unavailable()),
        };
        let repo = match repo {
            Ok(r) => r,
            Err(_) => return Ok(unavailable()),
        };
        let head = match repo.head_commit() {
            Ok(h) => h,
            Err(_) => return Ok(unavailable()),
        };
        let walk = match head.id().ancestors().all() {
            Ok(w) => w,
            Err(_) => return Ok(unavailable()),
        };

        let max_commits = 1000usize;
        let mut commit_count = 0;
        let mut last_touched_days: HashMap<PathBuf, u32> = HashMap::new();
        let now_secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);

        for res in walk {
            if commit_count >= max_commits {
                break;
            }
            let info = match res {
                Ok(info) => info,
                Err(e) => {
                    debug!("Skip commit during git activity walk: {}", e);
                    continue;
                }
            };
            let commit = match info.id().object().map(|obj| obj.into_commit()) {
                Ok(commit) => commit,
                Err(e) => {
                    debug!("Skip commit object during git activity walk: {}", e);
                    continue;
                }
            };
            let current_tree = match commit.tree() {
                Ok(tree) => tree,
                Err(e) => {
                    debug!("Skip tree during git activity walk: {}", e);
                    continue;
                }
            };
            let parent_id = commit.parent_ids().next();
            let parent_tree = if let Some(p_id) = parent_id {
                match p_id.object().map(|obj| obj.into_commit().tree()) {
                    Ok(Ok(tree)) => tree,
                    _ => repo.empty_tree(),
                }
            } else {
                repo.empty_tree()
            };

            let changes =
                match repo.diff_tree_to_tree(Some(&parent_tree), Some(&current_tree), None) {
                    Ok(changes) => changes,
                    Err(e) => {
                        debug!("Skip diff during git activity walk: {}", e);
                        continue;
                    }
                };

            let days = commit
                .time()
                .ok()
                .map(|t| ((now_secs - t.seconds).max(0) as f64 / 86400.0).ceil() as u32);

            if let Some(days) = days {
                for change in changes {
                    let locations: Vec<Vec<u8>> = match change {
                        gix::object::tree::diff::ChangeDetached::Addition { location, .. }
                        | gix::object::tree::diff::ChangeDetached::Deletion { location, .. }
                        | gix::object::tree::diff::ChangeDetached::Modification {
                            location, ..
                        } => vec![location.into()],
                        gix::object::tree::diff::ChangeDetached::Rewrite {
                            location,
                            source_location,
                            ..
                        } => vec![location.into(), source_location.into()],
                    };
                    for loc in locations {
                        let path_str = String::from_utf8_lossy(&loc).replace('\\', "/");
                        // First time we see a path wins: commits are walked newest-first.
                        last_touched_days
                            .entry(PathBuf::from(path_str))
                            .or_insert(days);
                    }
                }
            }

            commit_count += 1;
        }

        Ok(GitActivityIndex {
            last_touched_days,
            repo_available: true,
        })
    }

    pub(super) fn git_activity_score(&self, file_path: &Path) -> Result<f64> {
        let days = match self.days_since_last_commit(file_path)? {
            Some(d) => d,
            None => {
                return Ok(1.0);
            }
        };

        let threshold = self.config.git_inactivity_days as f64;
        if threshold <= 0.0 {
            return Ok(0.0);
        }

        let score = (days as f64 / threshold).min(1.0);
        Ok(score)
    }

    pub(super) fn days_since_last_commit(&self, file_path: &Path) -> Result<Option<u32>> {
        if let Some(ref index) = self.precomputed_git_activity {
            if !index.repo_available {
                return Ok(None);
            }
            let normalized = PathBuf::from(file_path.to_string_lossy().replace('\\', "/"));
            return Ok(Some(
                index
                    .last_touched_days
                    .get(&normalized)
                    .copied()
                    .unwrap_or(self.config.git_inactivity_days),
            ));
        }

        if let Some(cached) = self.git_activity_cache.borrow().get(file_path) {
            return Ok(*cached);
        }

        let calculate = || -> Result<Option<u32>> {
            let repo = match gix::discover(self.repo_path) {
                Ok(discovered) => gix::open(discovered.path()),
                Err(_) => return Ok(None),
            };
            let repo = match repo {
                Ok(r) => r,
                Err(_) => return Ok(None),
            };

            let head = match repo.head_commit() {
                Ok(h) => h,
                Err(_) => return Ok(None),
            };

            let file_str = file_path.to_string_lossy();
            let target_path = file_str.replace('\\', "/");

            let walk = match head.id().ancestors().all() {
                Ok(w) => w,
                Err(_) => return Ok(None),
            };

            let max_commits = 1000usize;
            let mut commit_count = 0;

            for res in walk {
                if commit_count >= max_commits {
                    break;
                }
                let info = match res {
                    Ok(info) => info,
                    Err(e) => {
                        debug!("Skip commit during git walk: {}", e);
                        continue;
                    }
                };

                let commit = match info.id().object().map(|obj| obj.into_commit()) {
                    Ok(commit) => commit,
                    Err(e) => {
                        debug!("Skip commit object: {}", e);
                        continue;
                    }
                };

                let current_tree = match commit.tree() {
                    Ok(tree) => tree,
                    Err(e) => {
                        debug!("Skip tree: {}", e);
                        continue;
                    }
                };

                let parent_id = commit.parent_ids().next();
                let parent_tree = if let Some(p_id) = parent_id {
                    match p_id.object().map(|obj| obj.into_commit().tree()) {
                        Ok(Ok(tree)) => tree,
                        _ => repo.empty_tree(),
                    }
                } else {
                    repo.empty_tree()
                };

                let changes =
                    match repo.diff_tree_to_tree(Some(&parent_tree), Some(&current_tree), None) {
                        Ok(changes) => changes,
                        Err(e) => {
                            debug!("Skip diff: {}", e);
                            continue;
                        }
                    };

                let mut touches_file = false;
                for change in changes {
                    let location = match change {
                        gix::object::tree::diff::ChangeDetached::Addition { location, .. }
                        | gix::object::tree::diff::ChangeDetached::Deletion { location, .. }
                        | gix::object::tree::diff::ChangeDetached::Modification {
                            location, ..
                        } => String::from_utf8_lossy(&location).into_owned(),
                        gix::object::tree::diff::ChangeDetached::Rewrite {
                            location,
                            source_location,
                            ..
                        } => {
                            let loc = String::from_utf8_lossy(&location).into_owned();
                            let src = String::from_utf8_lossy(&source_location).into_owned();
                            if loc.replace('\\', "/") == target_path
                                || src.replace('\\', "/") == target_path
                            {
                                touches_file = true;
                            }
                            continue;
                        }
                    };
                    if location.replace('\\', "/") == target_path {
                        touches_file = true;
                    }
                }

                if touches_file {
                    let commit_time = match commit.time() {
                        Ok(t) => t,
                        Err(e) => {
                            debug!("Skip commit with unreadable time: {}", e);
                            continue;
                        }
                    };
                    let commit_secs = commit_time.seconds;
                    let now_secs = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map(|d| d.as_secs() as i64)
                        .unwrap_or(commit_secs);
                    let days = ((now_secs - commit_secs).max(0) as f64 / 86400.0).ceil() as u32;
                    return Ok(Some(days));
                }

                commit_count += 1;
            }

            Ok(Some(self.config.git_inactivity_days))
        };

        let result = calculate()?;
        self.git_activity_cache
            .borrow_mut()
            .insert(file_path.to_path_buf(), result);
        Ok(result)
    }

    // ------------------------------------------------------------------
    // Test Coverage
    // ------------------------------------------------------------------

    pub(super) fn test_coverage_score(
        &self,
        symbol: &Symbol,
        file_path: &Path,
    ) -> Result<Option<f64>> {
        let symbol_id = match self.find_symbol_id(symbol, file_path) {
            Ok(Some(id)) => id,
            Ok(None) => return Ok(None),
            Err(e) => {
                warn!("Symbol id lookup failed for {}: {}", symbol.name, e);
                return Ok(None);
            }
        };

        if !self.mapping_table_nonempty()? {
            return Ok(None);
        }

        if let Some(ref cache) = self.precomputed_tested_symbols {
            if cache.contains(&symbol_id) {
                return Ok(Some(0.0));
            }
            return Ok(Some(1.0));
        }

        let conn = self.storage.get_connection();

        let count: i64 = match conn.query_row(
            "SELECT COUNT(*) FROM test_mapping WHERE tested_symbol_id = ?1",
            [symbol_id],
            |row| row.get(0),
        ) {
            Ok(c) => c,
            Err(e) => {
                warn!("test_mapping query failed for {}: {}", symbol.name, e);
                return Ok(None);
            }
        };

        if count > 0 {
            return Ok(Some(0.0));
        }

        match unnamed_tests::by_symbols(conn, &[symbol_id]) {
            Ok(links) if !links.is_empty() => return Ok(Some(0.0)),
            Ok(_) => {}
            Err(e) => {
                warn!("test link query failed for {}: {}", symbol.name, e);
                return Ok(None);
            }
        }

        let fallback_count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM test_outcome_history toh\n                 JOIN embeddings e ON toh.diff_embedding_id = e.id\n                 WHERE e.entity_id = ?1",
                [symbol_id.to_string()],
                |row| row.get(0),
            )
            .unwrap_or(0);

        if fallback_count > 0 {
            return Ok(Some(0.0));
        }

        Ok(Some(1.0))
    }

    pub(super) fn precompute_test_coverage(&self) -> Result<HashSet<i64>> {
        let conn = self.storage.get_connection();
        let mut tested = HashSet::new();

        let mut stmt = conn
            // Links to a whole file (module, coverage) name no symbol.
            .prepare("SELECT tested_symbol_id FROM test_mapping WHERE tested_symbol_id IS NOT NULL")
            .into_diagnostic()?;
        let rows = stmt
            .query_map([], |row| row.get::<_, i64>(0))
            .into_diagnostic()?;
        for row in rows {
            tested.insert(row.into_diagnostic()?);
        }
        for link in unnamed_tests::all(conn).into_diagnostic()? {
            tested.insert(link.symbol_id);
        }

        let mut stmt = conn
            .prepare(
                "SELECT e.entity_id FROM test_outcome_history toh \
             JOIN embeddings e ON toh.diff_embedding_id = e.id",
            )
            .into_diagnostic()?;
        let rows = stmt
            .query_map([], |row| row.get::<_, String>(0))
            .into_diagnostic()?;
        for row in rows {
            if let Ok(id) = row.into_diagnostic()?.parse::<i64>() {
                tested.insert(id);
            }
        }

        Ok(tested)
    }

    /// TA25: batch test-coverage lookup for a specific set of symbol ids.
    ///
    /// Issues two chunked queries (`test_mapping` and `test_outcome_history`
    /// via `embeddings`) and returns the ids that have any coverage. The
    /// result is bounded to the requested symbol set and does not load the
    /// full test history table.
    pub(super) fn precompute_test_coverage_for_symbols(
        &self,
        symbol_ids: &[i64],
    ) -> Result<HashSet<i64>> {
        if symbol_ids.is_empty() {
            return Ok(HashSet::new());
        }

        let conn = self.storage.get_connection();
        let mut tested = HashSet::new();
        const CHUNK_SIZE: usize = 500;

        for chunk in symbol_ids.chunks(CHUNK_SIZE) {
            let placeholders = std::iter::repeat_n("?", chunk.len())
                .collect::<Vec<_>>()
                .join(",");
            let query = format!(
                "SELECT DISTINCT tested_symbol_id FROM test_mapping WHERE tested_symbol_id IN ({})",
                placeholders
            );
            let mut stmt = conn.prepare(&query).into_diagnostic()?;
            let rows = stmt
                .query_map(rusqlite::params_from_iter(chunk), |row| {
                    row.get::<_, i64>(0)
                })
                .into_diagnostic()?;
            for row in rows {
                tested.insert(row.into_diagnostic()?);
            }
        }

        for link in unnamed_tests::by_symbols(conn, symbol_ids).into_diagnostic()? {
            tested.insert(link.symbol_id);
        }

        for chunk in symbol_ids.chunks(CHUNK_SIZE) {
            let placeholders = std::iter::repeat_n("?", chunk.len())
                .collect::<Vec<_>>()
                .join(",");
            let query = format!(
                "SELECT DISTINCT e.entity_id FROM test_outcome_history toh \
                 JOIN embeddings e ON toh.diff_embedding_id = e.id \
                 WHERE e.entity_id IN ({})",
                placeholders
            );
            let mut stmt = conn.prepare(&query).into_diagnostic()?;
            let str_chunk: Vec<String> = chunk.iter().map(|id| id.to_string()).collect();
            let rows = stmt
                .query_map(rusqlite::params_from_iter(&str_chunk), |row| {
                    row.get::<_, String>(0)
                })
                .into_diagnostic()?;
            for row in rows {
                if let Ok(id) = row.into_diagnostic()?.parse::<i64>() {
                    tested.insert(id);
                }
            }
        }

        Ok(tested)
    }

    /// TA25: batch single-hop reachability lookup for a specific set of
    /// symbol ids.
    ///
    /// A symbol is considered reachable if it is an entrypoint or a file uses it
    /// outside any function, or if one of those has a direct structural edge to
    /// it. The query is chunked
    /// at 500 ids per round-trip and never loads the full edge table.
    pub(super) fn precompute_reachability_for_symbols(
        &self,
        symbol_ids: &[i64],
    ) -> Result<HashSet<i64>> {
        if symbol_ids.is_empty() {
            return Ok(HashSet::new());
        }

        let conn = self.storage.get_connection();
        const CHUNK_SIZE: usize = 500;
        const ENTRYPOINT_KINDS: &str = "('ENTRYPOINT', 'HANDLER', 'PUBLIC_API')";

        let mut reachable = HashSet::new();

        for chunk in symbol_ids.chunks(CHUNK_SIZE) {
            let placeholders = std::iter::repeat_n("?", chunk.len())
                .collect::<Vec<_>>()
                .join(",");
            let query = format!(
                "SELECT DISTINCT ps.id \
                 FROM project_symbols ps \
                 WHERE ps.id IN ({}) \
                   AND ( \
                     ps.entrypoint_kind IN {ENTRYPOINT_KINDS} \
                     OR EXISTS ( \
                       SELECT 1 FROM structural_edges se \
                       JOIN project_symbols ep ON se.caller_symbol_id = ep.id \
                       WHERE se.callee_symbol_id = ps.id \
                         AND ep.entrypoint_kind IN {ENTRYPOINT_KINDS} \
                     ) \
                     OR EXISTS ( \
                       SELECT 1 FROM file_uses u WHERE u.callee_symbol_id = ps.id \
                     ) \
                     OR EXISTS ( \
                       SELECT 1 FROM structural_edges se \
                       JOIN file_uses u ON u.callee_symbol_id = se.caller_symbol_id \
                       WHERE se.callee_symbol_id = ps.id \
                     ) \
                   )",
                placeholders
            );
            let mut stmt = conn.prepare(&query).into_diagnostic()?;
            let rows = stmt
                .query_map(rusqlite::params_from_iter(chunk), |row| {
                    row.get::<_, i64>(0)
                })
                .into_diagnostic()?;
            for row in rows {
                reachable.insert(row.into_diagnostic()?);
            }
        }

        Ok(reachable)
    }

    fn repo_has_entrypoints(&self) -> Result<bool> {
        if let Some(present) = *self.entrypoints_present.borrow() {
            return Ok(present);
        }
        let conn = self.storage.get_connection();
        let count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM project_symbols WHERE entrypoint_kind IN ('ENTRYPOINT', 'HANDLER', 'PUBLIC_API')",
                [],
                |row| row.get(0),
            )
            .into_diagnostic()?;
        let present = count > 0;
        *self.entrypoints_present.borrow_mut() = Some(present);
        Ok(present)
    }

    fn mapping_table_nonempty(&self) -> Result<bool> {
        if let Some(present) = *self.test_mapping_nonempty.borrow() {
            return Ok(present);
        }
        let conn = self.storage.get_connection();
        let count: i64 = conn
            .query_row("SELECT COUNT(*) FROM test_mapping", [], |row| row.get(0))
            .into_diagnostic()?;
        let nonempty = count > 0 || unnamed_tests::any(conn).into_diagnostic()?;
        *self.test_mapping_nonempty.borrow_mut() = Some(nonempty);
        Ok(nonempty)
    }

    fn extensions_with_resolved_edges(&self) -> Result<HashSet<String>> {
        if let Some(cached) = self.extension_has_edges.borrow().as_ref() {
            return Ok(cached.clone());
        }
        let computed = self.compute_extensions_with_resolved_edges()?;
        *self.extension_has_edges.borrow_mut() = Some(computed.clone());
        Ok(computed)
    }

    /// Caller files with a resolved callee license an extension.
    ///
    /// Callee paths do not. Vendored callers do not, even when
    /// `include_vendor` is set: a language with no product caller edges
    /// stays reachability-unknown (0410). Neither do native edges of JavaScript
    /// and `.cts`: what `module.exports` gives out does not count as public, and
    /// `require` is not followed (0785).
    fn compute_extensions_with_resolved_edges(&self) -> Result<HashSet<String>> {
        let conn = self.storage.get_connection();
        let mut stmt = conn
            .prepare(
                "SELECT DISTINCT pf.file_path
                 FROM project_files pf
                 WHERE pf.parse_status != 'DELETED'
                   AND pf.id IN (
                     SELECT e.caller_file_id FROM structural_edges e
                     JOIN project_files f ON f.id = e.caller_file_id
                     WHERE e.callee_symbol_id IS NOT NULL
                       AND ((f.file_path NOT LIKE '%.js' AND f.file_path NOT LIKE '%.jsx'
                             AND f.file_path NOT LIKE '%.mjs' AND f.file_path NOT LIKE '%.cjs'
                             AND f.file_path NOT LIKE '%.cts')
                            OR e.evidence LIKE 'scip:%')
                   )",
            )
            .into_diagnostic()?;
        let rows = stmt
            .query_map([], |row| row.get::<_, String>(0))
            .into_diagnostic()?;
        let mut extensions = HashSet::new();
        for row in rows {
            let path = row.into_diagnostic()?;
            if crate::impact::hotspots::is_vendor_hotspot_path(&path) {
                continue;
            }
            if let Some(ext) = path_file_extension(Path::new(&path)) {
                extensions.insert(ext);
            }
        }
        Ok(extensions)
    }

    // ------------------------------------------------------------------
    // Symbol resolution helpers
    // ------------------------------------------------------------------

    pub(super) fn project_file_indexed(&self, stored_path: &str) -> Result<bool> {
        let conn = self.storage.get_connection();
        let count: i64 = if cfg!(target_os = "windows") {
            conn.query_row(
                "SELECT COUNT(*) FROM project_files \
                 WHERE LOWER(file_path) = LOWER(?1) AND parse_status != 'DELETED'",
                [stored_path],
                |row| row.get(0),
            )
            .into_diagnostic()?
        } else {
            conn.query_row(
                "SELECT COUNT(*) FROM project_files \
                 WHERE file_path = ?1 AND parse_status != 'DELETED'",
                [stored_path],
                |row| row.get(0),
            )
            .into_diagnostic()?
        };
        Ok(count > 0)
    }

    pub(super) fn get_symbols_for_file(&self, file_path: &Path) -> Result<FileSymbols> {
        let original_input = file_path.to_string_lossy().to_string();
        let normalized = normalize_file_path(self.repo_path, &original_input);

        debug!(
            original_input = original_input,
            normalized_path = normalized,
            "dead-code explain resolving file path"
        );

        // Strategy 1: exact normalized match (case-insensitive on Windows).
        let conn = self.storage.get_connection();
        let mut rows = self.query_symbols_with_ids_by_path(conn, &normalized)?;
        debug!(
            exact_match_count = rows.len(),
            normalized_path = normalized,
            "dead-code explain exact path query"
        );

        let mut stored_path = normalized.clone();
        if !rows.is_empty() {
            debug!(
                final_result_count = rows.len(),
                normalized_path = normalized,
                "dead-code explain resolved via exact match"
            );
            let symbols: Vec<Symbol> = rows.iter().map(|(s, _)| s.clone()).collect();
            let mut symbol_ids: SymbolIdMap = HashMap::new();
            for (symbol, id) in rows {
                let candidate = SymbolIdCandidate::of(&symbol, id);
                symbol_ids
                    .entry((
                        normalized.clone(),
                        symbol.name,
                        symbol.kind.as_str().to_string(),
                    ))
                    .or_default()
                    .push(candidate);
            }
            return Ok(FileSymbols {
                stored_path,
                symbols,
                symbol_ids,
            });
        }

        // Strategy 2: basename fallback for prefix mismatches (e.g. user typed
        // `src/hotspots.rs` but KG stores `crates/foo/src/hotspots.rs`).
        let basename = match std::path::Path::new(&normalized)
            .file_name()
            .and_then(|n| n.to_str())
        {
            Some(b) => b.to_string(),
            None => {
                debug!(
                    normalized_path = normalized,
                    "dead-code explain empty basename, no fallback possible"
                );
                return Ok(FileSymbols {
                    stored_path,
                    symbols: Vec::new(),
                    symbol_ids: HashMap::new(),
                });
            }
        };

        let candidates = self.query_file_paths_by_basename(conn, &basename)?;
        debug!(
            basename = basename,
            candidate_count = candidates.len(),
            "dead-code explain basename fallback candidates"
        );

        if candidates.is_empty() {
            debug!(
                normalized_path = normalized,
                basename = basename,
                "dead-code explain no candidates found"
            );
            return Ok(FileSymbols {
                stored_path,
                symbols: Vec::new(),
                symbol_ids: HashMap::new(),
            });
        }

        let selected = select_best_file_path_candidate(&normalized, &candidates)?;
        debug!(
            selected_path = selected,
            discarded = ?candidates.iter().filter(|p| *p != selected).collect::<Vec<_>>(),
            "dead-code explain selected basename fallback candidate"
        );

        stored_path = selected.to_string();
        rows = self.query_symbols_with_ids_by_path(conn, selected)?;
        debug!(
            final_result_count = rows.len(),
            selected_path = selected,
            "dead-code explain resolved via basename fallback"
        );

        let symbols: Vec<Symbol> = rows.iter().map(|(s, _)| s.clone()).collect();
        let mut symbol_ids: SymbolIdMap = HashMap::new();
        for (symbol, id) in rows {
            let candidate = SymbolIdCandidate::of(&symbol, id);
            symbol_ids
                .entry((
                    stored_path.clone(),
                    symbol.name,
                    symbol.kind.as_str().to_string(),
                ))
                .or_default()
                .push(candidate);
        }
        Ok(FileSymbols {
            stored_path,
            symbols,
            symbol_ids,
        })
    }

    /// Query symbols for a stored `file_path` value, returning each symbol
    /// together with its database id. Uses a case-insensitive comparison on
    /// Windows and exact match elsewhere.
    fn query_symbols_with_ids_by_path(
        &self,
        conn: &rusqlite::Connection,
        path: &str,
    ) -> Result<Vec<(Symbol, i64)>> {
        let sql = if cfg!(target_os = "windows") {
            "SELECT ps.id, ps.symbol_name, ps.symbol_kind, ps.is_public, ps.cognitive_complexity,\n\
                    ps.cyclomatic_complexity, ps.line_start, ps.line_end, ps.qualified_name,\n\
                    ps.byte_start, ps.byte_end, ps.entrypoint_kind, ps.metadata\n\
             FROM project_symbols ps\n\
             JOIN project_files pf ON ps.file_id = pf.id\n\
             WHERE LOWER(pf.file_path) = LOWER(?1)"
        } else {
            "SELECT ps.id, ps.symbol_name, ps.symbol_kind, ps.is_public, ps.cognitive_complexity,\n\
                    ps.cyclomatic_complexity, ps.line_start, ps.line_end, ps.qualified_name,\n\
                    ps.byte_start, ps.byte_end, ps.entrypoint_kind, ps.metadata\n\
             FROM project_symbols ps\n\
             JOIN project_files pf ON ps.file_id = pf.id\n\
             WHERE pf.file_path = ?1"
        };
        let mut stmt = conn.prepare(sql).into_diagnostic()?;
        let rows = stmt
            .query_map([path], Self::map_project_symbol_row_with_id)
            .into_diagnostic()?;
        let mut result = Vec::new();
        for row in rows {
            result.push(row.into_diagnostic()?);
        }
        Ok(result)
    }

    /// Return stored file paths whose basename matches `basename`.
    fn query_file_paths_by_basename(
        &self,
        conn: &rusqlite::Connection,
        basename: &str,
    ) -> Result<Vec<String>> {
        // Match both nested files (`%/<basename>`) and root-level files
        // (exact basename match with no directory prefix).
        let like_pattern = format!("%/{basename}");
        #[cfg(target_os = "windows")]
        let lower_basename = basename.to_lowercase();
        #[cfg(target_os = "windows")]
        let exact_param: [&str; 2] = [&like_pattern, &lower_basename];
        #[cfg(not(target_os = "windows"))]
        let exact_param: [&str; 2] = [&like_pattern, basename];
        let mut stmt = conn
            .prepare(
                "SELECT DISTINCT pf.file_path FROM project_files pf \
                 WHERE pf.file_path LIKE ?1 OR pf.file_path = ?2 \
                 OR LOWER(pf.file_path) = LOWER(?2)",
            )
            .into_diagnostic()?;
        let rows = stmt
            .query_map(exact_param, |row| row.get::<_, String>(0))
            .into_diagnostic()?;
        let mut paths = Vec::new();
        for row in rows {
            paths.push(row.into_diagnostic()?);
        }
        Ok(paths)
    }

    /// Map a `project_symbols` row into a `Symbol`. Extracted so both exact and
    /// fallback queries share the same row mapping.
    pub(super) fn map_project_symbol_row(
        row: &rusqlite::Row,
    ) -> std::result::Result<Symbol, rusqlite::Error> {
        let kind_str: String = row.get(1)?;
        let kind = crate::index::symbols::SymbolKind::parse(&kind_str)
            .unwrap_or(crate::index::symbols::SymbolKind::Function);
        let is_public: i32 = row.get(2)?;
        let entrypoint: Option<String> = row.get(10)?;
        let metadata_str: Option<String> = row.get(11)?;
        let metadata = metadata_str
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default();

        Ok(Symbol {
            name: row.get(0)?,
            kind,
            is_public: is_public != 0,
            cognitive_complexity: row.get(3)?,
            cyclomatic_complexity: row.get(4)?,
            line_start: row.get(5)?,
            line_end: row.get(6)?,
            qualified_name: row.get(7)?,
            byte_start: row.get(8)?,
            byte_end: row.get(9)?,
            entrypoint_kind: entrypoint,
            metadata,
        })
    }

    /// Map a `project_symbols` row into a `(Symbol, id)` pair. The row is
    /// expected to have `ps.id` as the first column, followed by the same
    /// columns as `map_project_symbol_row`.
    pub(super) fn map_project_symbol_row_with_id(
        row: &rusqlite::Row,
    ) -> std::result::Result<(Symbol, i64), rusqlite::Error> {
        let id: i64 = row.get(0)?;
        let kind_str: String = row.get(2)?;
        let kind = crate::index::symbols::SymbolKind::parse(&kind_str)
            .unwrap_or(crate::index::symbols::SymbolKind::Function);
        let is_public: i32 = row.get(3)?;
        let entrypoint: Option<String> = row.get(11)?;
        let metadata_str: Option<String> = row.get(12)?;
        let metadata = metadata_str
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default();

        Ok((
            Symbol {
                name: row.get(1)?,
                kind,
                is_public: is_public != 0,
                cognitive_complexity: row.get(4)?,
                cyclomatic_complexity: row.get(5)?,
                line_start: row.get(6)?,
                line_end: row.get(7)?,
                qualified_name: row.get(8)?,
                byte_start: row.get(9)?,
                byte_end: row.get(10)?,
                entrypoint_kind: entrypoint,
                metadata,
            },
            id,
        ))
    }

    pub(super) fn get_all_symbols(&self) -> Result<Vec<(Symbol, PathBuf)>> {
        let conn = self.storage.get_connection();
        let mut stmt = conn
            .prepare(
                "SELECT ps.symbol_name, ps.symbol_kind, ps.is_public, ps.cognitive_complexity,\n\
                         ps.cyclomatic_complexity, ps.line_start, ps.line_end, ps.qualified_name,\n\
                         ps.byte_start, ps.byte_end, ps.entrypoint_kind, ps.metadata, pf.file_path\n\
                  FROM project_symbols ps\n\
                  JOIN project_files pf ON ps.file_id = pf.id\n\
                  WHERE pf.parse_status != 'DELETED'\n\
                  ORDER BY replace(pf.file_path, '\\', '/'), (ps.line_start IS NULL), ps.line_start,\n\
                           (ps.byte_start IS NULL), ps.byte_start, ps.qualified_name, ps.symbol_kind,\n\
                           pf.file_path",
            )
            .into_diagnostic()?;
        // 0619: `scan_repo` sorts by confidence, file and name and keeps this
        // order between symbols of one name, so the rows come in a total semantic order (file, span, then the unique
        // (qualified_name, kind) within a file), not row-id order.
        let rows = stmt
            .query_map([], |row| {
                let symbol = Self::map_project_symbol_row(row)?;
                let file_path: String = row.get(12)?;
                Ok((symbol, PathBuf::from(file_path)))
            })
            .into_diagnostic()?;
        let mut symbols = Vec::new();
        for row in rows {
            symbols.push(row.into_diagnostic()?);
        }
        Ok(symbols)
    }
}

fn path_file_extension(path: &Path) -> Option<String> {
    let normalized = path.to_string_lossy().replace('\\', "/");
    let name = normalized.rsplit('/').next().filter(|n| !n.is_empty())?;
    let ext = name.rsplit_once('.')?.1;
    if ext.is_empty() {
        None
    } else {
        Some(ext.to_ascii_lowercase())
    }
}

/// Normalize a user-supplied file path for index lookup.
///
/// - Converts backslashes to forward slashes.
/// - Strips a leading `./`.
/// - Strips trailing slashes.
/// - Relativizes absolute paths against `repo_root` when they are inside it.
/// - On Windows, lowercases the result for case-insensitive comparison.
/// - Does **not** canonicalize symlinks.
pub(super) fn normalize_file_path(repo_root: &Path, input: &str) -> String {
    let mut path = input.replace('\\', "/");

    if path.starts_with("./") {
        path = path[2..].to_string();
    }
    while path.ends_with('/') {
        path.pop();
    }

    // Relativize absolute paths that sit under the repo root. We only do
    // lexical relativization; symlinks are intentionally not canonicalized.
    if let Ok(cwd) = std::env::current_dir() {
        let absolute = normalize_to_absolute(&cwd, &path);
        let root_forward = repo_root.to_string_lossy().replace('\\', "/");
        let root_clean = root_forward.trim_end_matches('/');
        let absolute_forward = absolute.replace('\\', "/");
        // On Windows, paths are case-insensitive — compare lowercased.
        #[cfg(target_os = "windows")]
        let (cmp_root, cmp_abs) = (root_clean.to_lowercase(), absolute_forward.to_lowercase());
        #[cfg(not(target_os = "windows"))]
        let (cmp_root, cmp_abs) = (root_clean.to_string(), absolute_forward.clone());
        if let Some(_stripped) = cmp_abs.strip_prefix(&cmp_root) {
            // Compute the relative suffix from the original (non-lowercased)
            // absolute path so we preserve the stored casing on Unix.
            let suffix_len = absolute_forward.len().saturating_sub(cmp_root.len());
            let relative = absolute_forward[absolute_forward.len() - suffix_len..]
                .trim_start_matches('/')
                .to_string();
            if !relative.is_empty() {
                path = relative;
            }
        }
    }

    #[cfg(target_os = "windows")]
    let path = path.to_lowercase();

    path
}

/// If `path` is already absolute, return it; otherwise join with `cwd`.
fn normalize_to_absolute(cwd: &Path, path: &str) -> String {
    let candidate = Path::new(path);
    if candidate.is_absolute() {
        path.to_string()
    } else {
        cwd.join(path).to_string_lossy().to_string()
    }
}

/// Pick the best candidate from a basename fallback, or error if the match is
/// ambiguous.
fn select_best_file_path_candidate<'a>(
    normalized_input: &'a str,
    candidates: &'a [String],
) -> Result<&'a str> {
    let best = candidates
        .iter()
        .max_by(|a, b| {
            longest_common_path_suffix(normalized_input, a)
                .cmp(&longest_common_path_suffix(normalized_input, b))
                .then_with(|| b.len().cmp(&a.len())) // tie-break: shorter stored path wins
        })
        .ok_or_else(|| miette::miette!("No candidate file paths available"))?;

    let lcs = longest_common_path_suffix(normalized_input, best);
    let basename = std::path::Path::new(normalized_input)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(normalized_input);

    // Weak match: only the basename is common. Return an error listing the
    // ambiguous candidates instead of guessing.
    if lcs == basename {
        let list = candidates.join(", ");
        return Err(miette::miette!(
            "Multiple files match '{basename}': {list}. Please provide a more specific path."
        ));
    }

    Ok(best.as_str())
}

/// Length of the longest common *suffix* (tail) between two slash-normalized
/// paths. For path matching, what matters is how many trailing components
/// overlap between the user input and the stored path (e.g. `src/main.rs`
/// matches `crates/foo/src/main.rs` on the final two components).
fn longest_common_path_suffix(a: &str, b: &str) -> String {
    let a_parts: Vec<&str> = a.split('/').collect();
    let b_parts: Vec<&str> = b.split('/').collect();
    let min_len = a_parts.len().min(b_parts.len());
    let mut common = Vec::new();
    for i in 0..min_len {
        let a_idx = a_parts.len() - 1 - i;
        let b_idx = b_parts.len() - 1 - i;
        let a_part = if cfg!(target_os = "windows") {
            a_parts[a_idx].to_lowercase()
        } else {
            a_parts[a_idx].to_string()
        };
        let b_part = if cfg!(target_os = "windows") {
            b_parts[b_idx].to_lowercase()
        } else {
            b_parts[b_idx].to_string()
        };
        if a_part == b_part {
            common.push(a_parts[a_idx]);
        } else {
            break;
        }
    }
    common.reverse();
    common.join("/")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_file_path_backslash_and_dot_slash() {
        let root = Path::new("/repo");
        assert_eq!(normalize_file_path(root, ".\\src\\main.rs"), "src/main.rs");
        assert_eq!(normalize_file_path(root, "./src/main.rs"), "src/main.rs");
        assert_eq!(normalize_file_path(root, "src\\util.rs"), "src/util.rs");
    }

    #[test]
    fn normalize_file_path_trailing_slash() {
        let root = Path::new("/repo");
        assert_eq!(normalize_file_path(root, "src/main.rs/"), "src/main.rs");
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn normalize_file_path_lowercase_on_windows() {
        let root = Path::new("C:\\repo");
        assert_eq!(normalize_file_path(root, "SRC\\Main.Rs"), "src/main.rs");
    }

    #[cfg(not(target_os = "windows"))]
    #[test]
    fn normalize_file_path_preserve_case_on_unix() {
        let root = Path::new("/repo");
        assert_eq!(normalize_file_path(root, "SRC/Main.Rs"), "SRC/Main.Rs");
    }

    #[test]
    fn longest_common_path_suffix_basic() {
        assert_eq!(
            longest_common_path_suffix("src/main.rs", "crates/foo/src/main.rs"),
            "src/main.rs"
        );
        assert_eq!(longest_common_path_suffix("a/b/c", "x/y/b/c"), "b/c");
        assert_eq!(longest_common_path_suffix("x/y", "a/b"), "");
    }

    #[test]
    fn select_best_candidate_prefers_longest_common_prefix() {
        let candidates = vec![
            "crates/foo/src/main.rs".to_string(),
            "src/main.rs".to_string(),
        ];
        let best = select_best_file_path_candidate("src/main.rs", &candidates).unwrap();
        assert_eq!(best, "src/main.rs");
    }

    #[test]
    fn select_best_candidate_tie_break_shorter_path() {
        let candidates = vec!["a/src/main.rs".to_string(), "b/src/main.rs".to_string()];
        let best = select_best_file_path_candidate("src/main.rs", &candidates).unwrap();
        // Both share `src/main.rs` only and have equal length. `Iterator::max_by`
        // returns the last element when the comparison is equal, so the second
        // candidate is deterministic here.
        assert_eq!(best, "b/src/main.rs");
    }

    #[test]
    fn select_best_candidate_errors_on_weak_basename_match() {
        let candidates = vec!["src/a/mod.rs".to_string(), "src/b/mod.rs".to_string()];
        let err = select_best_file_path_candidate("mod.rs", &candidates).unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("Multiple files match 'mod.rs'"), "{msg}");
        assert!(msg.contains("src/a/mod.rs"), "{msg}");
        assert!(msg.contains("src/b/mod.rs"), "{msg}");
    }
}
