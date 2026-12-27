//! File-scope binding rows for call resolution (0092 Part 1).
//!
//! A binding answers "does segment `X` enter this file's scope, and is it
//! local?" Keys are **bound names** (aliases / last segments), not raw import
//! paths. Wildcards are stored as non-enumerable and never prove locality.

use crate::index::call_facts::RUST_PLACE;
use serde::{Deserialize, Serialize};

/// One binding that enters a file's scope (pre-persist; no file_id yet).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
pub struct FileBinding {
    /// Name that enters scope (alias or last path segment; `*` for wildcards).
    pub bound_name: String,
    /// Original import / module path text (e.g. `std::fs`, `crate::util::fs`).
    pub source_path: String,
    /// `use` | `mod` | `mod_inline` | `import` | `from_import` | …
    pub binding_kind: String,
    /// 0 for wildcards — never proves locality for any segment.
    pub is_enumerable: bool,
    /// 1 when proven local (`mod` decl; `use` of `crate`/`self`/`super` path).
    pub is_local: bool,
}

/// Runtime view used by [`crate::index::resolve::resolve_callee`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BindingInfo {
    pub source_path: String,
    pub binding_kind: String,
    pub is_enumerable: bool,
    pub is_local: bool,
}

impl From<&FileBinding> for BindingInfo {
    fn from(b: &FileBinding) -> Self {
        BindingInfo {
            source_path: b.source_path.clone(),
            binding_kind: b.binding_kind.clone(),
            is_enumerable: b.is_enumerable,
            is_local: b.is_local,
        }
    }
}

/// Sort bindings deterministically for insert (DoD-7).
pub fn sort_bindings(bindings: &mut [FileBinding]) {
    bindings.sort_by(|a, b| {
        a.bound_name
            .cmp(&b.bound_name)
            .then(a.source_path.cmp(&b.source_path))
            .then(a.binding_kind.cmp(&b.binding_kind))
    });
}

/// Kind of a Rust `use` whose name another `use` of the file binds to a
/// different path. The rows do not say which scope each one belongs to, so the
/// resolver does not widen its lookup for such a name (0731).
const USE_CONFLICT: &str = "use_conflict";

/// Whether `binding` is a Rust `use`, also one of several with different paths.
pub(crate) fn is_use(binding: &BindingInfo) -> bool {
    matches!(binding.binding_kind.as_str(), "use" | USE_CONFLICT)
}

/// Combine a further row for a bound name with the one already chosen: an
/// enumerable local binding wins, otherwise the first one stays.
pub(crate) fn merge_binding(existing: &mut BindingInfo, new: BindingInfo) {
    // All globs of Rust and Python are kept, one path to a line: any of them
    // can bring in a name (0799). So are the lines of a `rust_place` row.
    if matches!(
        existing.binding_kind.as_str(),
        "use_wildcard" | "from_import_wildcard" | RUST_PLACE
    ) && existing.binding_kind == new.binding_kind
    {
        existing.source_path.push('\n');
        existing.source_path.push_str(&new.source_path);
        return;
    }
    let path = |b: &BindingInfo| b.source_path.trim_end_matches("::self").to_string();
    let conflict = is_use(existing) && is_use(&new) && path(existing) != path(&new);
    if (new.is_local && new.is_enumerable) && !(existing.is_local && existing.is_enumerable) {
        *existing = new;
    }
    if conflict {
        existing.binding_kind = USE_CONFLICT.to_string();
    }
}

/// Build bound_name → BindingInfo map. Rows that share a bound name are
/// combined by [`merge_binding`] in sort order.
pub fn bindings_to_map(bindings: &[FileBinding]) -> std::collections::HashMap<String, BindingInfo> {
    let mut sorted = bindings.to_vec();
    sort_bindings(&mut sorted);
    let mut map = std::collections::HashMap::new();
    for b in sorted {
        map.entry(b.bound_name.clone())
            .and_modify(|existing: &mut BindingInfo| {
                merge_binding(existing, BindingInfo::from(&b));
            })
            .or_insert_with(|| BindingInfo::from(&b));
    }
    map
}

/// Whether a Rust `use` source path is proven local (crate/self/super rooted).
pub fn rust_use_is_local(source_path: &str) -> bool {
    let p = source_path.trim();
    p == "crate"
        || p == "self"
        || p == "super"
        || p.starts_with("crate::")
        || p.starts_with("self::")
        || p.starts_with("super::")
}
