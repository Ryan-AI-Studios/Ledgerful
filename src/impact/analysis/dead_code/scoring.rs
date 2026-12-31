use super::*;
use std::collections::HashMap;

/// Exact `#[cfg(test)]` containers in one file, sorted and deduped.
fn cfg_test_ranges_from<'b>(symbols: impl IntoIterator<Item = &'b Symbol>) -> Vec<(i32, i32)> {
    let mut ranges = Vec::new();
    for symbol in symbols {
        let Some(cfg) = symbol.metadata.get("cfg") else {
            continue;
        };
        if !crate::index::languages::rust::symbols::cfg_attr_is_exact_test(cfg) {
            continue;
        }
        let (Some(start), Some(end)) = (symbol.byte_start, symbol.byte_end) else {
            continue;
        };
        if start >= 0 && end >= start {
            ranges.push((start, end));
        }
    }
    ranges.sort_unstable();
    ranges.dedup();
    ranges
}

fn symbol_is_cfg_test(symbol: &Symbol, ranges: &[(i32, i32)]) -> bool {
    if symbol
        .metadata
        .get("cfg")
        .is_some_and(|cfg| crate::index::languages::rust::symbols::cfg_attr_is_exact_test(cfg))
    {
        return true;
    }
    let (Some(start), Some(end)) = (symbol.byte_start, symbol.byte_end) else {
        return false;
    };
    ranges.iter().any(|&(container_start, container_end)| {
        start >= container_start
            && end <= container_end
            && (start != container_start || end != container_end)
    })
}

impl<'a> ConfidenceScorer<'a> {
    /// Score a single symbol. Returns `None` if the symbol is an entrypoint itself,
    /// a standard trait (when `include_traits` is false), or if the final confidence
    /// falls below the threshold after name-based penalties are applied.
    ///
    /// A direct call does not see sibling `#[cfg(test)]` ranges. File and repo
    /// scans pass those ranges in.
    pub fn score_symbol(
        &self,
        symbol: &Symbol,
        file_path: &Path,
    ) -> Result<Option<DeadCodeFinding>> {
        self.score_symbol_inner(symbol, file_path, true, &[])
    }

    fn score_symbol_inner(
        &self,
        symbol: &Symbol,
        file_path: &Path,
        omit_paths: bool,
        cfg_test_ranges: &[(i32, i32)],
    ) -> Result<Option<DeadCodeFinding>> {
        if filters::is_entrypoint(symbol) {
            return Ok(None);
        }

        if filters::is_bin_or_crate_main(symbol, file_path) {
            return Ok(None);
        }

        if !crate::index::resolve::is_callable_kind(symbol.kind.as_str()) {
            return Ok(None);
        }

        if filters::is_reexport(symbol) {
            return Ok(None);
        }

        let path_key = file_path.to_string_lossy().replace('\\', "/");
        let cfg_test = symbol_is_cfg_test(symbol, cfg_test_ranges);
        let test_classified = crate::index::test_mapping::is_test_path(&path_key) || cfg_test;

        if omit_paths {
            if !self.include_tests && test_classified {
                if crate::index::test_mapping::is_test_path(&path_key) {
                    self.omitted_test_paths
                        .borrow_mut()
                        .insert(path_key.clone());
                }
                return Ok(None);
            }
            if !self.include_vendor && crate::impact::hotspots::is_vendor_hotspot_path(&path_key) {
                self.omitted_vendor_paths.borrow_mut().insert(path_key);
                return Ok(None);
            }
        }

        if !self.include_traits && filters::is_standard_trait(symbol) {
            return Ok(None);
        }

        if self.declares_used_function(symbol, file_path)? {
            return Ok(None);
        }

        let reachability = self.reachability_score(symbol, file_path)?;
        let git_activity = self.git_activity_score(file_path)?;
        let (raw_confidence, test_coverage) = if test_classified {
            let sum = self.config.reachability_weight + self.config.git_activity_weight;
            let raw = if sum <= 0.0 {
                0.0
            } else {
                (self.config.reachability_weight * reachability.unwrap_or(0.0)
                    + self.config.git_activity_weight * git_activity)
                    / sum
            };
            (raw, None)
        } else {
            let test_coverage = self.test_coverage_score(symbol, file_path)?;
            (
                self.blend(reachability, git_activity, test_coverage),
                test_coverage,
            )
        };
        let penalty = filters::name_penalty(&symbol.name);
        // DX4: apply the derive-based penalty for Struct/Enum symbols that
        // carry an implicit-usage `#[derive(...)]` trait (serde, Debug, etc.).
        // Applied after the name penalty and before the threshold gate, and
        // deliberately independent of `include_traits` (that flag governs
        // *explicit* trait impls, which CG-F6 handles via `is_standard_trait`).
        let derive_penalty = filters::derive_penalty(symbol);
        let confidence = (raw_confidence - penalty - derive_penalty).max(0.0);

        if confidence < self.config.confidence_threshold {
            return Ok(None);
        }

        let mut factors = Vec::new();
        if reachability.is_some_and(|v| v >= 1.0) {
            factors.push(ConfidenceFactor::UnreachableFromEntrypoints);
        }
        if git_activity > 0.0 {
            let days = self
                .days_since_last_commit(file_path)?
                .unwrap_or(self.config.git_inactivity_days);
            factors.push(ConfidenceFactor::GitInactive {
                days_since_last_commit: days,
            });
        }
        if test_coverage.is_some_and(|v| v >= 1.0) {
            factors.push(ConfidenceFactor::NoTestCoverage);
        }

        let mut recommendation = format!(
            "Symbol '{}' in {} has {:.0}% confidence of being dead code. Consider reviewing for removal or adding tests.",
            symbol.name,
            file_path.display(),
            confidence * 100.0
        );

        if let Some(cfg) = symbol.metadata.get("cfg") {
            recommendation.push_str(&format!(" Note: symbol is feature-gated via {}.", cfg));
        }

        Ok(Some(DeadCodeFinding {
            symbol_name: symbol.name.clone(),
            file_path: file_path.to_path_buf(),
            confidence,
            factors,
            recommendation,
            line_start: symbol.line_start.map(|v| v.max(0) as usize),
            line_end: symbol.line_end.map(|v| v.max(0) as usize),
        }))
    }

    /// Score all symbols in a file.
    pub fn score_file(&self, file_path: &Path) -> Result<Vec<DeadCodeFinding>> {
        let resolved = self.get_symbols_for_file(file_path)?;
        self.score_resolved_symbols(&resolved)
    }

    /// Score an already-resolved set of file symbols using the stored path for
    /// cache keys and SQL lookups.
    pub(super) fn score_resolved_symbols(
        &self,
        resolved: &FileSymbols,
    ) -> Result<Vec<DeadCodeFinding>> {
        self.score_resolved_symbols_inner(resolved, true)
    }

    fn score_resolved_symbols_inner(
        &self,
        resolved: &FileSymbols,
        omit_paths: bool,
    ) -> Result<Vec<DeadCodeFinding>> {
        let stored_path = Path::new(&resolved.stored_path);
        let cfg_test_ranges = cfg_test_ranges_from(resolved.symbols.iter());
        let mut findings = Vec::new();
        for symbol in &resolved.symbols {
            if let Some(finding) =
                self.score_symbol_inner(symbol, stored_path, omit_paths, &cfg_test_ranges)?
            {
                findings.push(finding);
            }
        }
        findings.sort_unstable();
        Ok(findings)
    }

    /// Optimized per-file explanation used by `dead-code --explain <file>`.
    ///
    /// This path skips the full-repo `precompute()` and `scan_repo()` caches:
    /// it only queries the knowledge graph / SQLite for symbols in the
    /// requested file, scores reachability/test-coverage/git-activity for those
    /// symbols alone, and returns a structured `DeadCodeExplanation`.
    pub fn explain_file(&mut self, file_path: &Path) -> Result<DeadCodeExplanation> {
        let resolved = self.get_symbols_for_file(file_path)?;
        self.precompute_for_file_with_symbols(&resolved)?;
        let findings = self.score_resolved_symbols_inner(&resolved, false)?;
        let file_str = file_path.display().to_string();
        let mut explanation =
            crate::impact::analysis::dead_code::compute_dead_code_explanation(&file_str, &findings);
        explanation.indexed =
            !resolved.symbols.is_empty() || self.project_file_indexed(&resolved.stored_path)?;
        Ok(explanation)
    }

    /// Full-repo scan (used by the standalone `dead-code` command): the `limit`
    /// findings with the highest confidence. Every symbol is scored, as the
    /// strongest finding can be in the last file; call `precompute` before.
    pub fn scan_repo(&self, limit: usize) -> Result<Vec<DeadCodeFinding>> {
        let start = std::time::Instant::now();
        let symbols = self.get_all_symbols()?;
        let total_symbols = symbols.len();
        let mut range_map: HashMap<String, Vec<(i32, i32)>> = HashMap::new();
        let mut grouped: HashMap<String, Vec<usize>> = HashMap::new();
        for (idx, (_, file_path)) in symbols.iter().enumerate() {
            let key = file_path.to_string_lossy().replace('\\', "/");
            grouped.entry(key).or_default().push(idx);
        }
        for (key, idxs) in &grouped {
            range_map.insert(
                key.clone(),
                cfg_test_ranges_from(idxs.iter().map(|idx| &symbols[*idx].0)),
            );
        }
        let mut scanned = 0usize;
        let mut findings = Vec::new();
        for (symbol, file_path) in &symbols {
            scanned += 1;
            let key = file_path.to_string_lossy().replace('\\', "/");
            let empty: &[(i32, i32)] = &[];
            let ranges = range_map.get(&key).map(Vec::as_slice).unwrap_or(empty);
            if let Some(finding) = self.score_symbol_inner(symbol, file_path, true, ranges)? {
                findings.push(finding);
            }
        }
        // Stable: symbols of one name in one file stay in the order of the file.
        findings.sort();
        findings.truncate(limit);
        debug!(
            total_symbols,
            scanned,
            findings = findings.len(),
            elapsed_ms = start.elapsed().as_millis() as u64,
            "dead-code scan_repo complete"
        );
        Ok(findings)
    }

    pub(super) fn blend(
        &self,
        reachability: Option<f64>,
        git_activity: f64,
        test_coverage: Option<f64>,
    ) -> f64 {
        let sum = self.config.reachability_weight
            + self.config.git_activity_weight
            + self.config.test_coverage_weight;
        if sum <= 0.0 {
            return 0.0;
        }
        (self.config.reachability_weight * reachability.unwrap_or(0.0)
            + self.config.git_activity_weight * git_activity
            + self.config.test_coverage_weight * test_coverage.unwrap_or(0.0))
            / sum
    }
}
