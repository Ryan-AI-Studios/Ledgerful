//! Tree-sitter queries, each compiled at most once per process.

use miette::{Result, miette};
use std::sync::LazyLock;
use tree_sitter::{Language, Query};

pub(crate) type CachedQuery = LazyLock<Result<Query, String>>;

/// The compiled query, or the compile error with its message unchanged.
pub(crate) fn get(query: &'static CachedQuery) -> Result<&'static Query> {
    query.as_ref().map_err(|message| miette!("{message}"))
}

fn compile(language: &Language, source: &str) -> Result<Query, String> {
    Query::new(language, source).map_err(|error| error.to_string())
}

/// TypeScript and TSX are two grammars: one text, two compiled queries.
const TYPESCRIPT_SYMBOLS_SOURCE: &str = r#"
        (function_declaration name: (identifier) @name) @symbol
        (class_declaration name: (type_identifier) @name) @symbol
        (abstract_class_declaration name: (type_identifier) @name) @symbol
        (interface_declaration name: (type_identifier) @name) @symbol
        (type_alias_declaration name: (type_identifier) @name) @symbol
        (enum_declaration name: (identifier) @name) @symbol
        (method_definition name: [(property_identifier) (private_property_identifier)] @name) @symbol
        (method_signature name: (property_identifier) @name) @symbol
        (abstract_method_signature name: (property_identifier) @name) @symbol
        (function_signature name: (identifier) @name) @symbol
        (generator_function_declaration name: (identifier) @name) @symbol
        (arrow_function) @arrow
        (function_expression) @arrow
        (generator_function) @arrow
    "#;

const TYPESCRIPT_TESTS_SOURCE: &str = r#"
        (call_expression
          function: (identifier) @func_name
          arguments: (arguments (string) @test_desc)) @call
    "#;

const TYPESCRIPT_IMPORTS_SOURCE: &str = r#"
        (import_statement source: (string (string_fragment) @import))
        (import_require_clause source: (string (string_fragment) @import))
    "#;

const TYPESCRIPT_EXPORTS_SOURCE: &str = r#"
        (export_statement declaration: (function_declaration name: (identifier) @export))
        (export_statement declaration: (generator_function_declaration name: (identifier) @export))
        (export_statement declaration: (class_declaration name: (type_identifier) @export))
        (export_statement declaration: (interface_declaration name: (type_identifier) @export))
        (export_statement declaration: (type_alias_declaration name: (type_identifier) @export))
        (export_statement declaration: (enum_declaration name: (identifier) @export))
    "#;

const TYPESCRIPT_CHUNKS_SOURCE: &str = r#"
            (function_declaration name: (identifier) @name) @symbol
            (class_declaration name: (type_identifier) @name) @symbol
            (interface_declaration name: (type_identifier) @name) @symbol
            (method_definition name: (property_identifier) @name) @symbol
            (export_statement declaration: (function_declaration name: (identifier) @name)) @symbol
            (generator_function_declaration name: (identifier) @name) @symbol
            (export_statement declaration: (generator_function_declaration name: (identifier) @name)) @symbol
        "#;

macro_rules! queries {
    ($($name:ident: $language:expr => $source:expr;)*) => {
        $(
            pub(crate) static $name: CachedQuery =
                LazyLock::new(|| compile(&$language.into(), $source));
        )*

        #[cfg(test)]
        static ALL: &[(&str, &CachedQuery)] = &[$((stringify!($name), &$name)),*];
    };
}

queries! {
    TYPESCRIPT_SYMBOLS: tree_sitter_typescript::LANGUAGE_TYPESCRIPT => TYPESCRIPT_SYMBOLS_SOURCE;
    TSX_SYMBOLS: tree_sitter_typescript::LANGUAGE_TSX => TYPESCRIPT_SYMBOLS_SOURCE;
    PYTHON_DECORATORS: tree_sitter_python::LANGUAGE => r#"
        (decorated_definition
          (decorator) @deco
          definition: (function_definition name: (identifier) @func_name)) @def
    "#;
    RUST_ATTRIBUTES: tree_sitter_rust::LANGUAGE => r#"
        (function_item
          name: (identifier) @func_name)
        (attribute_item) @attr
    "#;
    TYPESCRIPT_TESTS: tree_sitter_typescript::LANGUAGE_TYPESCRIPT => TYPESCRIPT_TESTS_SOURCE;
    TSX_TESTS: tree_sitter_typescript::LANGUAGE_TSX => TYPESCRIPT_TESTS_SOURCE;
    PYTHON_SYMBOLS: tree_sitter_python::LANGUAGE => r#"
        (function_definition name: (identifier) @name) @symbol
        (class_definition name: (identifier) @name) @symbol
    "#;
    // function_signature_item = trait method declarations (no body) — §2.8b coverage.
    RUST_SYMBOLS: tree_sitter_rust::LANGUAGE => r#"
        (function_item name: (identifier) @name) @symbol
        (function_signature_item name: (identifier) @name) @symbol
        (struct_item name: (type_identifier) @name) @symbol
        (enum_item name: (type_identifier) @name) @symbol
        (trait_item name: (type_identifier) @name) @symbol
        (mod_item name: (identifier) @name) @symbol
        (type_item name: (type_identifier) @name) @symbol
        (use_declaration) @symbol
        (impl_item) @symbol
    "#;
    GO_FUNCTIONS: tree_sitter_go::LANGUAGE => r#"(function_declaration name: (identifier) @name)"#;
    GO_CONSTANTS: tree_sitter_go::LANGUAGE => r#"(const_declaration (const_spec name: (identifier) @name))"#;
    GO_VARIABLES: tree_sitter_go::LANGUAGE => r#"(var_spec name: (identifier) @name)"#;
    GO_METHODS: tree_sitter_go::LANGUAGE => r#"(method_declaration name: (field_identifier) @name)"#;
    GO_TYPE_SPECS: tree_sitter_go::LANGUAGE => r#"
        (type_declaration (type_spec name: (type_identifier) @name) @spec)
        (type_declaration (type_alias name: (type_identifier) @name) @spec)
    "#;
    RUST_IMPORTS: tree_sitter_rust::LANGUAGE => r#"(use_declaration argument: (_) @import)"#;
    RUST_EXPORTS: tree_sitter_rust::LANGUAGE => r#"
        (function_item (visibility_modifier) name: (identifier) @export)
        (struct_item (visibility_modifier) name: (type_identifier) @export)
        (enum_item (visibility_modifier) name: (type_identifier) @export)
        (trait_item (visibility_modifier) name: (type_identifier) @export)
        (mod_item (visibility_modifier) name: (identifier) @export)
        (type_item (visibility_modifier) name: (type_identifier) @export)
    "#;
    TYPESCRIPT_IMPORTS: tree_sitter_typescript::LANGUAGE_TYPESCRIPT => TYPESCRIPT_IMPORTS_SOURCE;
    TSX_IMPORTS: tree_sitter_typescript::LANGUAGE_TSX => TYPESCRIPT_IMPORTS_SOURCE;
    TYPESCRIPT_EXPORTS: tree_sitter_typescript::LANGUAGE_TYPESCRIPT => TYPESCRIPT_EXPORTS_SOURCE;
    TSX_EXPORTS: tree_sitter_typescript::LANGUAGE_TSX => TYPESCRIPT_EXPORTS_SOURCE;
    PYTHON_IMPORTS: tree_sitter_python::LANGUAGE => r#"
        (import_statement name: (dotted_name) @import)
        (import_from_statement module_name: (dotted_name) @import)
    "#;
    PYTHON_EXPORTS: tree_sitter_python::LANGUAGE => r#"
        (module (function_definition name: (identifier) @export))
        (module (class_definition name: (identifier) @export))
    "#;
    GO_IMPORTS: tree_sitter_go::LANGUAGE => r#"(import_spec path: (interpreted_string_literal) @import)"#;
    GO_EXPORTS: tree_sitter_go::LANGUAGE => r#"
        (function_declaration name: (identifier) @export)
        (method_declaration name: (field_identifier) @export)
        (type_declaration (type_spec name: (type_identifier) @export))
        (type_declaration (type_alias name: (type_identifier) @export))
        (const_declaration (const_spec name: (identifier) @export))
        (var_declaration (var_spec name: (identifier) @export))
        (var_declaration (var_spec_list (var_spec name: (identifier) @export)))
    "#;
    CPP_INCLUDES: tree_sitter_cpp::LANGUAGE => r#"(preproc_include path: (_) @import)"#;
    TYPESCRIPT_CHUNKS: tree_sitter_typescript::LANGUAGE_TYPESCRIPT => TYPESCRIPT_CHUNKS_SOURCE;
    TSX_CHUNKS: tree_sitter_typescript::LANGUAGE_TSX => TYPESCRIPT_CHUNKS_SOURCE;
    PYTHON_CHUNKS: tree_sitter_python::LANGUAGE => r#"
            (function_definition name: (identifier) @name) @symbol
            (class_definition name: (identifier) @name) @symbol
        "#;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_query_compiles_once() {
        for &(name, cell) in ALL {
            let first = get(cell).unwrap_or_else(|error| panic!("{name}: {error}"));
            let second = get(cell).unwrap_or_else(|error| panic!("{name}: {error}"));
            assert!(std::ptr::eq(first, second), "{name}");
        }
    }
}
