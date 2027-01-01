use super::*;
use crate::index::languages::rust::extract_symbols;
use std::path::Path;

/// The indexed files of a small project, read as the index reads them.
struct Project {
    facts: RustFacts,
    /// (path, qualified name, symbol id, file id)
    symbols: Vec<(&'static str, String, i64, i64)>,
    files: Vec<(&'static str, i64)>,
}

impl Project {
    fn new(sources: &[(&'static str, &str)]) -> Self {
        let files: Vec<(&'static str, i64)> = sources.iter().map(|(p, _)| *p).zip(1..).collect();
        let mut symbols = Vec::new();
        let mut rows = Vec::new();
        for ((path, content), (_, file_id)) in sources.iter().zip(&files) {
            for symbol in extract_symbols(content).unwrap().unwrap() {
                let id = rows.len() as i64 + 1;
                let qualified = symbol.qualified_name.unwrap_or_else(|| symbol.name.clone());
                symbols.push((*path, qualified, id, *file_id));
                let metadata = serde_json::to_string(&symbol.metadata).unwrap();
                rows.push((id, *file_id, symbol.name, metadata));
            }
        }
        let index = ImportIndex::new(
            Path::new("no-such-repository"),
            files.iter().map(|(path, id)| (*id, *path)),
        );
        let facts = RustFacts::new(
            &index,
            rows.iter()
                .map(|(id, file, name, m)| (*id, *file, name.as_str(), Some(m.as_str()))),
        );
        Self {
            facts,
            symbols,
            files,
        }
    }

    /// Whether a call in `caller` can reach `name` of `path`.
    fn reaches(&self, caller: &str, path: &str, name: &str) -> bool {
        self.fits(caller, path, name, None, false)
    }

    fn fits(
        &self,
        caller: &str,
        path: &str,
        name: &str,
        args: Option<usize>,
        method: bool,
    ) -> bool {
        let (_, _, symbol_id, file_id) = self
            .symbols
            .iter()
            .find(|(p, qualified, _, _)| *p == path && qualified == name)
            .unwrap();
        let caller_id = self.files.iter().find(|(p, _)| *p == caller).unwrap().1;
        let candidate = ResolveCandidate {
            symbol_id: *symbol_id,
            file_id: *file_id,
            symbol_name: name.to_string(),
            qualified_name: name.to_string(),
            symbol_kind: "Function".to_string(),
        };
        let reach = Reach {
            facts: &self.facts,
            args,
            method,
            owner: None,
            around: &Around::default(),
            unseen: None,
            receiver: &[],
            given: &[],
            class_from: &[],
            hidden: Hidden::default(),
            made: None,
            object: None,
        };
        reach.allows(&candidate, caller_id)
    }
}

const ITEMS: &str = "fn own() {}\n\
    pub(self) fn same() {}\n\
    pub(super) fn up() {}\n\
    pub(crate) fn inside() {}\n\
    pub(in crate::a) fn under_a() {}\n\
    pub fn open() {}\n\
    pub struct T;\n\
    impl T { fn hidden(&self) {} }\n\
    impl Show for T { fn show(&self) {} }\n\
    pub trait Named { fn name(&self) {} }\n\
    mod tests;\n";

fn layout() -> Project {
    Project::new(&[
        ("src/lib.rs", "mod a;\nmod other;\n"),
        ("src/main.rs", "fn main() {}\n"),
        ("src/a.rs", "mod b;\nmod sibling;\n"),
        ("src/a/b.rs", ITEMS),
        ("src/a/b/tests.rs", ""),
        ("src/a/sibling.rs", ""),
        ("src/other.rs", ""),
        ("tests/t.rs", ""),
    ])
}

#[test]
fn each_visibility_reaches_its_modules_and_no_others() {
    let project = layout();
    let callers = [
        "src/a/b.rs",
        "src/a/b/tests.rs",
        "src/a.rs",
        "src/a/sibling.rs",
        "src/other.rs",
        "src/lib.rs",
        "src/main.rs",
        "tests/t.rs",
    ];
    for (name, reached) in [
        ("own", 2),
        ("same", 2),
        ("T.hidden", 2),
        ("up", 4),
        ("under_a", 4),
        ("inside", 6),
        ("open", 8),
        ("T.show", 8),
        ("Named.name", 8),
    ] {
        for (i, caller) in callers.iter().enumerate() {
            let found = project.reaches(caller, "src/a/b.rs", name);
            assert_eq!(found, i < reached, "{name} from {caller}");
        }
    }
}

#[test]
fn a_call_with_another_number_of_arguments_is_not_a_call_of_it() {
    let project = Project::new(&[(
        "src/lib.rs",
        "pub struct T;\n\
         impl T { pub fn m(&self, a: u8) {} pub fn new(a: u8) {} }\n\
         pub fn free(a: u8, b: u8) {}\n\
         extern \"C\" { pub fn log(f: u8, ...); }\n",
    )]);
    let fits =
        |name, args, method| project.fits("src/lib.rs", "src/lib.rs", name, Some(args), method);
    assert!(fits("T.m", 1, true));
    assert!(!fits("T.m", 0, true));
    assert!(!fits("T.m", 2, true));
    // `T::m(x, a)` counts `self`.
    assert!(fits("T.m", 2, false));
    assert!(!fits("T.m", 1, false));
    // No `receiver.name(..)` reaches a function without `self`.
    assert!(!fits("T.new", 1, true));
    assert!(fits("T.new", 1, false));
    assert!(fits("free", 2, false));
    assert!(!fits("free", 3, false));
    // C-variadic.
    assert!(fits("log", 4, false));
}

#[test]
fn a_module_that_path_loads_stands_below_its_declaring_file() {
    let project = Project::new(&[
        ("src/lib.rs", "mod state;\nmod other;\n"),
        (
            "src/state.rs",
            "#[path = \"state_writes.rs\"]\nmod writes;\nfn root() {}\n",
        ),
        (
            "src/state_writes.rs",
            "pub(super) fn save() {}\n#[path = \"state_more.rs\"]\nmod more;\n",
        ),
        ("src/state_more.rs", "fn deep() {}\n"),
        ("src/other.rs", ""),
    ]);
    assert!(project.reaches("src/state_writes.rs", "src/state.rs", "root"));
    assert!(project.reaches("src/state_more.rs", "src/state.rs", "root"));
    assert!(project.reaches("src/state.rs", "src/state_writes.rs", "save"));
    assert!(!project.reaches("src/other.rs", "src/state.rs", "root"));
    assert!(!project.reaches("src/other.rs", "src/state_writes.rs", "save"));
    assert!(!project.reaches("src/state.rs", "src/state_more.rs", "deep"));
}

#[test]
fn a_file_of_two_modules_is_reached_from_both() {
    let project = Project::new(&[
        (
            "src/lib.rs",
            "#[path = \"../tests/common/guard.rs\"]\nmod guard;\n",
        ),
        ("tests/t.rs", "mod common;\n"),
        ("tests/common/mod.rs", "mod guard;\nfn setup() {}\n"),
        ("tests/common/guard.rs", "pub(super) fn hold() {}\n"),
    ]);
    for caller in ["src/lib.rs", "tests/common/mod.rs"] {
        assert!(
            project.reaches(caller, "tests/common/guard.rs", "hold"),
            "{caller}"
        );
    }
}

#[test]
fn a_file_that_an_inline_module_may_load_stays() {
    let project = Project::new(&[
        ("src/lib.rs", "mod a;\nmod b;\n"),
        ("src/a.rs", "mod inner { mod f; pub fn h() {} }\n"),
        ("src/b.rs", "#[path = \"a/inner/f.rs\"]\nmod f;\n"),
        ("src/a/inner/f.rs", "pub(super) fn g() {}\n"),
    ]);
    for caller in ["src/a.rs", "src/b.rs"] {
        assert!(project.reaches(caller, "src/a/inner/f.rs", "g"), "{caller}");
    }
}

#[test]
fn without_a_proven_place_the_candidate_stays() {
    let project = Project::new(&[
        (
            "src/lib.rs",
            "mod a;\ncfg_if! { mod hidden; }\nfn root() {}\n",
        ),
        ("src/a.rs", "fn own() {}\n"),
        // No `mod` line that the index shows, as for a macro or `include!`.
        ("src/hidden.rs", "fn inner() {}\n"),
    ]);
    assert!(project.reaches("src/hidden.rs", "src/a.rs", "own"));
    assert!(project.reaches("src/a.rs", "src/hidden.rs", "inner"));
    // `a` is a child of the crate root.
    assert!(project.reaches("src/a.rs", "src/lib.rs", "root"));
}

#[test]
fn a_row_without_facts_stays() {
    let index = ImportIndex::new(Path::new("no-such-repository"), [(1, "src/lib.rs")]);
    let facts = RustFacts::new(
        &index,
        [(7, 1, "old", Some("{\"signature\":\"fn old()\"}"))],
    );
    let candidate = ResolveCandidate {
        symbol_id: 7,
        file_id: 1,
        symbol_name: "old".to_string(),
        qualified_name: "T.old".to_string(),
        symbol_kind: "Function".to_string(),
    };
    let reach = Reach {
        facts: &facts,
        args: Some(9),
        method: true,
        owner: None,
        around: &Around::default(),
        unseen: None,
        receiver: &[],
        given: &[],
        class_from: &[],
        hidden: Hidden::default(),
        made: None,
        object: None,
    };
    assert!(reach.allows(&candidate, 2));
}
