use crate::index::symbols::Symbol;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::Path;

mod go;
mod python;
mod rust;
pub(crate) mod typescript;

pub use python::detect_python_entrypoints;
pub use rust::detect_rust_entrypoints;
pub use typescript::detect_typescript_entrypoints;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
#[derive(Default)]
pub enum EntrypointKind {
    Entrypoint,
    Handler,
    PublicApi,
    Test,
    Ffi,
    Macro,
    #[default]
    Internal,
}

impl EntrypointKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            EntrypointKind::Entrypoint => "ENTRYPOINT",
            EntrypointKind::Handler => "HANDLER",
            EntrypointKind::PublicApi => "PUBLIC_API",
            EntrypointKind::Test => "TEST",
            EntrypointKind::Ffi => "FFI",
            EntrypointKind::Macro => "MACRO",
            EntrypointKind::Internal => "INTERNAL",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "ENTRYPOINT" => Some(EntrypointKind::Entrypoint),
            "HANDLER" => Some(EntrypointKind::Handler),
            "PUBLIC_API" => Some(EntrypointKind::PublicApi),
            "TEST" => Some(EntrypointKind::Test),
            "FFI" => Some(EntrypointKind::Ffi),
            "MACRO" => Some(EntrypointKind::Macro),
            "INTERNAL" => Some(EntrypointKind::Internal),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct EntrypointStats {
    pub entrypoints: usize,
    pub handlers: usize,
    pub public_apis: usize,
    pub tests: usize,
    pub ffi: usize,
    pub macros: usize,
    pub internal: usize,
}

/// Result of classifying a single symbol's entrypoint kind.
pub struct SymbolClassification {
    /// Its place in the list of symbols that was classified. A name alone can stand
    /// for several, such as `new` of two types. `None` for the file as a whole.
    pub position: Option<usize>,
    pub symbol_name: String,
    pub kind: EntrypointKind,
    pub confidence: f64,
    pub evidence: String,
}

/// Sets `entrypoint_kind` on each function of `content` that is an entry point or
/// a handler, for a change run, which reads symbols from the source and not from
/// the index. The classification is the one of the index; Go has its own here,
/// which the index does not use. Only a mark about the function itself counts
/// (confidence 0.9 and up): one that a file gives to all its public symbols, as an
/// entry file, a default export or a Flask application file does, names no one.
pub(crate) fn mark_own_entrypoints(path: &Path, content: &str, symbols: &mut [Symbol]) {
    let Some(extension) = path.extension().and_then(|e| e.to_str()) else {
        return;
    };
    let file = path.to_string_lossy().replace('\\', "/");
    let found = match extension {
        "rs" => detect_rust_entrypoints(content, symbols),
        "ts" | "tsx" | "js" | "jsx" | "mjs" | "cjs" | "mts" | "cts" => {
            detect_typescript_entrypoints(content, symbols, &file)
        }
        "py" => detect_python_entrypoints(content, symbols, &file),
        "go" => go::detect_go_entrypoints(path, content, symbols),
        _ => return,
    };
    for class in found {
        let told = matches!(
            class.kind,
            EntrypointKind::Entrypoint | EntrypointKind::Handler
        );
        if !told || class.confidence < 0.9 {
            continue;
        }
        if let Some(symbol) = class.position.and_then(|at| symbols.get_mut(at)) {
            symbol.entrypoint_kind = Some(class.kind.as_str().to_string());
        }
    }
}

/// The attributes or decorators of the functions of a file: name, then the start of
/// each function of that name with what is written on it.
pub(crate) type Marks = HashMap<String, Vec<(usize, Vec<String>)>>;

/// What is written on `symbol` itself. A route on a function says nothing about a
/// method of its name. Without a position only a single function can be meant.
fn marks_of<'m>(marks: &'m Marks, symbol: &Symbol) -> &'m [String] {
    let named = marks.get(&symbol.name).map_or(&[][..], Vec::as_slice);
    let own = match symbol.byte_start {
        Some(start) => named.iter().find(|(at, _)| i32::try_from(*at) == Ok(start)),
        None if named.len() == 1 => named.first(),
        None => None,
    };
    own.map_or(&[], |(_, marks)| marks.as_slice())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `qualified name KIND` of each symbol, sorted.
    fn kinds(file: &str, content: &str) -> Vec<String> {
        let path = std::path::Path::new(file);
        let symbols = crate::index::languages::parse_symbols(path, content);
        let symbols = symbols.unwrap().unwrap();
        let found = if file.ends_with(".rs") {
            detect_rust_entrypoints(content, &symbols)
        } else {
            detect_python_entrypoints(content, &symbols, file)
        };
        let mut told: Vec<String> = found
            .iter()
            .filter_map(|class| {
                let symbol = &symbols[class.position?];
                assert_eq!(symbol.name, class.symbol_name);
                let name = symbol.qualified_name.as_ref().unwrap_or(&symbol.name);
                Some(format!("{name} {}", class.kind.as_str()))
            })
            .collect();
        told.sort();
        told
    }

    /// 0783: what is written on a function says nothing about its namesakes, in
    /// any order.
    #[test]
    fn an_attribute_counts_for_its_own_function_only() {
        let rust = [
            "#[no_mangle]\nfn load() {}\n",
            "#[actix_web::get(\"/\")]\nasync fn index() {}\n",
            "#[tokio::main]\nasync fn run() {}\n",
            "struct S;\nimpl S {\nfn load(&self) {}\nfn index(&self) {}\nfn run(&self) {}\n}\n",
            "#[cfg(test)]\nmod tests {\n#[test]\nfn load() {}\nfn index() {}\nfn run() {}\n}\n",
        ];
        let python = [
            "@app.get('/')\n@cached\ndef index():\n    pass\n",
            "class _Repo:\n    def index(self):\n        pass\n",
        ];
        for turn in 0..rust.len() {
            let mut blocks = rust;
            blocks.rotate_left(turn);
            assert_eq!(
                kinds("src/a.rs", &blocks.concat()),
                [
                    "S.index INTERNAL",
                    "S.load INTERNAL",
                    "S.run INTERNAL",
                    "index HANDLER",
                    "load PUBLIC_API",
                    "run ENTRYPOINT",
                    "tests::index INTERNAL",
                    "tests::load TEST",
                    "tests::run INTERNAL",
                ],
                "{turn}"
            );
        }
        for blocks in [python, [python[1], python[0]]] {
            let told = kinds("app/a.py", &blocks.concat());
            assert!(told.contains(&"index HANDLER".to_string()), "{told:?}");
            assert!(
                told.contains(&"_Repo.index PUBLIC_API".to_string()),
                "{told:?}"
            );
        }
    }

    /// `name KIND` of each symbol that a change run marks.
    fn marked(file: &str, content: &str) -> Vec<String> {
        let path = std::path::Path::new(file);
        let symbols = crate::index::languages::parse_symbols(path, content);
        let mut symbols = symbols.unwrap().unwrap();
        mark_own_entrypoints(path, content, &mut symbols);
        let mut told: Vec<String> = symbols
            .iter()
            .filter_map(|s| Some(format!("{} {}", s.name, s.entrypoint_kind.as_ref()?)))
            .collect();
        told.sort();
        told
    }

    /// 0875: a change run marks an entry point or handler, and nothing else.
    #[test]
    fn a_change_run_marks_entry_points_and_handlers() {
        let rust = "fn main() {}\n#[actix_web::get(\"/\")]\nasync fn index() {}\n\
                    pub fn helper() {}\nfn plain() {}\n";
        assert_eq!(
            marked("src/main.rs", rust),
            ["index HANDLER", "main ENTRYPOINT"]
        );
        let python = "@app.get('/')\ndef index():\n    pass\n\ndef main():\n    pass\n\n\
                      def helper():\n    pass\n\nif __name__ == '__main__':\n    main()\n";
        assert_eq!(
            marked("app/a.py", python),
            ["index HANDLER", "main ENTRYPOINT"]
        );
        let typescript = "export function getUser(req, res) {}\nexport function helper() {}\n\
                          app.get('/u', getUser);\n";
        assert_eq!(marked("src/index.ts", typescript), ["getUser HANDLER"]);
        let go = "package main\n\nimport \"net/http\"\n\n\
                  func health(w http.ResponseWriter, r *http.Request) {}\n\n\
                  func helper() {}\n\n\
                  func main() {\n\thttp.HandleFunc(\"/health/{id}\", health)\n}\n";
        assert_eq!(marked("main.go", go), ["health HANDLER", "main ENTRYPOINT"]);
    }

    /// 0875: a mark that a file gives to all its public symbols names no one, and
    /// `main` of a Go package other than `main` is no entry point.
    #[test]
    fn a_change_run_marks_no_symbol_for_its_file_alone() {
        let export = "export default function App() {}\nexport function helper() {}\n";
        assert_eq!(marked("src/index.ts", export), Vec::<String>::new());
        let flask = "app = Flask(__name__)\n\ndef helper():\n    pass\n";
        assert_eq!(marked("app/a.py", flask), Vec::<String>::new());
        assert_eq!(
            marked("lib/a.go", "package lib\n\nfunc main() {}\n"),
            Vec::<String>::new()
        );
    }

    #[test]
    fn test_entrypoint_kind_serialization() {
        assert_eq!(
            serde_json::to_string(&EntrypointKind::Entrypoint).unwrap(),
            "\"ENTRYPOINT\""
        );
        assert_eq!(
            serde_json::to_string(&EntrypointKind::PublicApi).unwrap(),
            "\"PUBLIC_API\""
        );
        let deserialized: EntrypointKind = serde_json::from_str("\"HANDLER\"").unwrap();
        assert_eq!(deserialized, EntrypointKind::Handler);
    }

    #[test]
    fn test_entrypoint_kind_default() {
        assert_eq!(EntrypointKind::default(), EntrypointKind::Internal);
    }
}
