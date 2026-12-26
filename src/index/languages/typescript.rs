mod calls;
mod common;
mod models;
mod observability;
mod routes;
mod symbols;

pub use calls::extract_calls;
pub use models::extract_data_models;
pub use observability::{
    extract_error_handling, extract_logging_patterns, extract_telemetry_patterns,
};
pub use routes::extract_routes;
pub use symbols::extract_symbols;
pub(crate) use symbols::{select_ts_language, select_ts_query};

// Tests are co-located in their respective sub-modules. The one here
// goes through every reader of a script.
#[cfg(test)]
mod tests {
    use super::*;
    use crate::index::entrypoint::typescript::{parse_typescript_handlers, parse_typescript_tests};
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
        // `languages::extract_*` gives routes, models and patterns of `.tsx` only.
        for file in [
            "src/models/page.tsx",
            "src/models/page.jsx",
            "src/models/page.js",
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
            let handlers = parse_typescript_handlers(path, PAGE);
            assert!(handlers.contains_key("app_get"), "{file}");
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
}
