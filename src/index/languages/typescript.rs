mod calls;
mod common;
mod given_out;
mod models;
mod observability;
mod routes;
mod symbols;
mod this_calls;

pub(crate) use calls::ScriptClasses;
pub use calls::extract_calls;
pub(crate) use calls::{has_minified_name, is_minified};
pub(crate) use common::{
    exported_name, function_value, hosted_function, member_values, prototype_writes, script_methods,
};
pub use models::extract_data_models;
pub use observability::{
    extract_error_handling, extract_logging_patterns, extract_telemetry_patterns,
};
pub(crate) use routes::join_prefix;
pub use routes::{extract_file_routes, extract_routes};
pub use symbols::extract_symbols;
pub(crate) use symbols::{select_ts_language, select_ts_query};

// Tests are co-located in their respective sub-modules. The one here
// goes through every reader of a script.
#[cfg(test)]
mod tests {
    use super::*;
    use crate::index::entrypoint::typescript::parse_typescript_tests;
    use crate::index::entrypoint::{EntrypointKind, detect_typescript_entrypoints};
    use crate::index::metrics::NativeComplexityScorer;
    use crate::index::references::{extract_file_bindings, extract_import_export};
    use std::path::Path;

    /// Text such as `it's` between tags spoils the rest of a file for a grammar
    /// without JSX.
    const PAGE: &str = r#"import { helper } from './helper';
export function Page({ open }) {
  if (open) { return <p>it's {open ? 'a' : 'b'} <Row /></p>; }
  return <div>don't</div>;
}
export interface User { name: string }
export function load() {
  try { console.error('x'); } catch (e) { throw e; }
}
import { late } from './late';
app.get('/items', load);
it('late', () => { prom.Counter('x'); });
"#;

    #[test]
    fn every_reader_reads_jsx() {
        // `languages::extract_*` leaves out models of `.js` and `.jsx`.
        for file in [
            "src/models/page.tsx",
            "src/models/page.jsx",
            "src/models/page.js",
            "src/models/page.mjs",
            "src/models/page.cjs",
        ] {
            // `interface` is no JavaScript, but the grammar takes it.
            let path = Path::new(file);
            let symbols = extract_symbols(PAGE, Some(path)).unwrap().unwrap();

            let score = NativeComplexityScorer::new()
                .score_supported_path(camino::Utf8Path::new(file), PAGE)
                .unwrap();
            let crate::index::metrics::ComplexityResult::Scored(score) = score else {
                panic!("{file}: no score");
            };
            assert!(!score.ast_incomplete, "{file}");
            let page = score.functions.iter().find(|f| f.name == "Page").unwrap();
            assert!(page.cyclomatic >= 3, "{file}: {}", page.cyclomatic);

            let names = extract_import_export(path, PAGE).unwrap().unwrap();
            assert_eq!(names.imported_from, ["./helper", "./late"], "{file}");
            assert!(
                names.exported_symbols.contains(&"load".to_string()),
                "{file}"
            );
            let bindings = extract_file_bindings(path, PAGE).unwrap().unwrap();
            assert_eq!(bindings.len(), 2, "{file}");

            assert_eq!(
                extract_routes(path, PAGE, &symbols).unwrap().len(),
                1,
                "{file}"
            );
            assert_eq!(
                extract_data_models(path, PAGE, &symbols).unwrap().len(),
                1,
                "{file}"
            );
            assert_eq!(
                extract_logging_patterns(path, PAGE).unwrap().len(),
                1,
                "{file}"
            );
            assert!(
                !extract_error_handling(path, PAGE).unwrap().is_empty(),
                "{file}"
            );
            assert_eq!(parse_typescript_tests(path, PAGE), ["it"], "{file}");
            assert_eq!(
                extract_telemetry_patterns(path, PAGE).unwrap().len(),
                1,
                "{file}"
            );
            let chunks = crate::semantic::chunker::AstChunker::chunk_file(path, PAGE).unwrap();
            assert!(chunks.iter().any(|c| c.name == "load"), "{file}");
        }
    }

    /// A test that leaves out an extension of the index would pass for the wrong
    /// reason, so this goes through all that count as a script.
    #[test]
    fn every_script_extension_is_read_everywhere() {
        use crate::index::orchestrator::SUPPORTED_EXTENSIONS;
        let text = "import { b } from './b';\nexport function run() { b(process.env.HOME); }\n";
        let mut scripts = 0;
        for extension in SUPPORTED_EXTENSIONS {
            if !extension.ends_with("ts") && !extension.ends_with("js") && !extension.ends_with('x')
                || extension.ends_with("xx")
            {
                continue;
            }
            scripts += 1;
            let file = format!("src/a.{extension}");
            let path = Path::new(&file);
            let language = crate::index::languages::Language::from_extension(extension);
            assert_eq!(
                language,
                Some(crate::index::languages::Language::TypeScript)
            );
            let symbols = crate::index::languages::parse_symbols(path, text).unwrap();
            let symbols = symbols.unwrap();
            assert!(symbols.iter().any(|s| s.name == "run"), "{file}");
            let calls = crate::index::languages::extract_calls(path, text, &symbols).unwrap();
            assert_eq!(calls.len(), 1, "{file}");
            assert!(
                extract_import_export(path, text).unwrap().is_some(),
                "{file}"
            );
            assert!(
                extract_file_bindings(path, text).unwrap().is_some(),
                "{file}"
            );
            assert!(crate::index::topology::is_source_file(&file), "{file}");
            let test = format!("src/a.test.{extension}");
            assert!(crate::index::test_mapping::is_test_path(&test), "{test}");
            assert!(
                crate::impact::hotspots::is_excluded_hotspot_path(&test),
                "{test}"
            );
            let main = format!("src/index.{extension}");
            let found = detect_typescript_entrypoints(text, &symbols, &main);
            assert!(
                found.iter().any(|f| f.kind == EntrypointKind::Entrypoint),
                "{main}"
            );
        }
        assert_eq!(scripts, 8);
    }
}
