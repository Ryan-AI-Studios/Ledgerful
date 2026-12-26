use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "camelCase")]
pub enum SymbolKind {
    Function,
    Method,
    Class,
    Struct,
    Enum,
    Trait,
    Interface,
    Type,
    Variable,
    Constant,
    Module,
}

impl SymbolKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            SymbolKind::Function => "Function",
            SymbolKind::Method => "Method",
            SymbolKind::Class => "Class",
            SymbolKind::Struct => "Struct",
            SymbolKind::Enum => "Enum",
            SymbolKind::Trait => "Trait",
            SymbolKind::Interface => "Interface",
            SymbolKind::Type => "Type",
            SymbolKind::Variable => "Variable",
            SymbolKind::Constant => "Constant",
            SymbolKind::Module => "Module",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "Function" => Some(SymbolKind::Function),
            "Method" => Some(SymbolKind::Method),
            "Class" => Some(SymbolKind::Class),
            "Struct" => Some(SymbolKind::Struct),
            "Enum" => Some(SymbolKind::Enum),
            "Trait" => Some(SymbolKind::Trait),
            "Interface" => Some(SymbolKind::Interface),
            "Type" => Some(SymbolKind::Type),
            "Variable" => Some(SymbolKind::Variable),
            "Constant" => Some(SymbolKind::Constant),
            "Module" => Some(SymbolKind::Module),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "camelCase")]
pub struct Symbol {
    pub name: String,
    pub kind: SymbolKind,
    pub is_public: bool,
    pub cognitive_complexity: Option<i32>,
    pub cyclomatic_complexity: Option<i32>,
    #[serde(default)]
    pub line_start: Option<i32>,
    #[serde(default)]
    pub line_end: Option<i32>,
    #[serde(default)]
    pub qualified_name: Option<String>,
    #[serde(default)]
    pub byte_start: Option<i32>,
    #[serde(default)]
    pub byte_end: Option<i32>,
    #[serde(default)]
    pub entrypoint_kind: Option<String>,
    #[serde(default)]
    pub metadata: std::collections::BTreeMap<String, String>,
}

/// `metadata` key of a Rust item whose visibility is narrower than `pub`, such as
/// `pub(crate)`. Such an item still has `is_public`.
pub const META_NARROWED_VISIBILITY: &str = "narrowedVisibility";

/// `metadata` key of a name of a Rust `pub use` list that the index has no row
/// for: its one row for the declaration has another name.
pub const META_NOT_INDEXED: &str = "notIndexed";

/// `metadata` key of a Rust item that exists only in test builds.
pub const META_IN_TESTS: &str = "inTests";

impl Symbol {
    /// A `#[test]`, or an item under a `#[cfg(test)]` of its file. Known for Rust.
    pub fn is_in_tests(&self) -> bool {
        self.metadata.contains_key(META_IN_TESTS)
    }

    /// A Rust function with `#[test]`, not a helper of the tests.
    pub fn is_test_function(&self) -> bool {
        self.metadata.get("test").is_some_and(|test| test == "true")
    }

    /// Whether the index can have a row for this symbol. Without one, a row of
    /// that name belongs to another item, such as the re-exported one.
    pub fn is_indexed(&self) -> bool {
        !self.metadata.contains_key(META_NOT_INDEXED)
    }

    /// Public beyond its crate as far as its own modifier says.
    pub fn is_exported(&self) -> bool {
        self.is_public && !self.metadata.contains_key(META_NARROWED_VISIBILITY)
    }
}
