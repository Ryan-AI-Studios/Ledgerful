use crate::index::bindings::bindings_to_map;
use crate::index::call_facts::add_call_facts;
use crate::index::references::extract_file_bindings;
use crate::index::resolve::{
    Around, FileBindings, Hidden, ImportIndex, Imports, Reach, ResolveInput, RustFacts,
    build_resolve_maps, file_facts, resolve_callee, resolve_candidate_from_row,
};
use std::collections::HashMap;
use std::path::Path;

const FILES: [&str; 2] = ["src/other.rs", "src/far.rs"];

/// The answer for `name()` in `src/other.rs`, whose text is `text`, at a place
/// written `modules|scope`: a function of `functions`, or a status.
/// `src/far.rs` declares `help`.
fn call(text: &str, functions: &[&str], place: &str, name: &str) -> String {
    let mut candidates = Vec::new();
    let mut targets = Vec::new();
    let declared = functions
        .iter()
        .map(|function| (0, *function))
        .chain([(1, "help")]);
    for (id, (file_id, function)) in declared.enumerate() {
        let bare = function.rsplit("::").next().unwrap();
        candidates.push(resolve_candidate_from_row(
            id as i64,
            file_id,
            bare.to_string(),
            function.to_string(),
            "Function".to_string(),
        ));
        targets.push(if file_id == 0 {
            function.to_string()
        } else {
            format!("far {function}")
        });
    }
    let (by_bare, by_qualified) = build_resolve_maps(candidates);
    let files = || {
        FILES
            .iter()
            .enumerate()
            .map(|(id, path)| (id as i64, *path))
    };
    let index = ImportIndex::new(Path::new("no-such-root"), files());
    let path = Path::new(FILES[0]);
    let mut rows = extract_file_bindings(path, text).unwrap().unwrap();
    add_call_facts(path, text, &mut rows).unwrap();
    let bindings: FileBindings = HashMap::from([(0, bindings_to_map(&rows))]);
    let facts = RustFacts::default();
    let (modules, scope) = place.split_once('|').unwrap();
    let around = Around {
        modules: modules.to_string(),
        scope: scope.to_string(),
    };
    let result = resolve_callee(ResolveInput {
        callee_name: name,
        caller_file_id: 0,
        candidates_by_bare_name: &by_bare,
        candidates_by_qualified: &by_qualified,
        caller_module_path: Some("crate::other"),
        caller_bindings: &bindings[&0],
        module_path_by_file: &HashMap::new(),
        rust_method_call: None,
        files: &file_facts(files()),
        imports: Some(Imports {
            index: &index,
            bindings: &bindings,
        }),
        reach: Some(Reach {
            facts: &facts,
            args: None,
            method: false,
            owner: None,
            around: &around,
            unseen: None,
            receiver: &[],
            given: &[],
            class_from: &[],
            hidden: Hidden::default(),
            made: None,
            object: None,
        }),
    });
    match result.callee_symbol_id {
        Some(id) => targets[id as usize].clone(),
        None => result.status.as_str().to_string(),
    }
}

/// `help` outside, one in `test_util`, and `tests` with `uses`.
fn with(uses: &str) -> String {
    format!(
        "pub fn help() {{}}\nmod test_util {{ pub fn help() {{}} }}\n\
         mod tests {{ {uses} fn a() {{ help(); }} }}\n"
    )
}

const BOTH: [&str; 2] = ["help", "test_util::help"];

#[test]
fn a_use_of_a_sibling_module_leads_to_its_function() {
    for uses in [
        "use super::test_util::*;",
        "use super::test_util::help;",
        "use crate::other::test_util::help;",
        "use super::{test_util::*};",
        "use super::{test_util::help};",
        // The name goes before a glob.
        "use super::*; use super::test_util::help;",
        "use std::fmt::*; use super::test_util::*;",
        // The `use` of a function body.
        "fn b() { use super::test_util::help; }",
    ] {
        let place = if uses.starts_with("fn b") {
            "tests|tests::b"
        } else {
            "tests|tests::a"
        };
        let found = call(&with(uses), &BOTH, place, "help");
        assert_eq!(found, "test_util::help", "{uses}");
    }
    let alias = with("use super::test_util::help as h;");
    assert_eq!(
        call(&alias, &BOTH, "tests|tests::a", "h"),
        "test_util::help"
    );
}

#[test]
fn super_keeps_leading_outside_and_two_globs_are_ambiguous() {
    for (uses, expected) in [
        ("use super::*;", "help"),
        ("use super::help;", "help"),
        ("use super::*; use super::test_util::*;", "AMBIGUOUS"),
        ("use super::test_util::*; use crate::far::*;", "AMBIGUOUS"),
    ] {
        let found = call(&with(uses), &BOTH, "tests|tests::a", "help");
        assert_eq!(found, expected, "{uses}");
    }
    let text = "mod a { pub fn help() {} }\nmod b { pub fn help() {} }\n\
                mod tests { use super::a::*; use super::b::*; fn t() { help(); } }\n";
    let found = call(text, &["a::help", "b::help"], "tests|tests::t", "help");
    assert_eq!(found, "AMBIGUOUS");
    // `super::*` also gives what the module above takes.
    let text = "use crate::far::help;\nmod test_util { pub fn help() {} }\n\
                mod tests { use super::*; use super::test_util::*; }\n";
    let found = call(text, &["test_util::help"], "tests|tests::a", "help");
    assert_eq!(found, "AMBIGUOUS");
}

#[test]
fn a_use_of_one_module_does_not_count_in_another() {
    let text = "fn run() { fn help() {} }\nmod test_util { pub fn help() {} }\n\
                mod uses { use super::test_util::*; }\nmod tests { fn a() { help(); } }\n";
    let functions = ["run::help", "test_util::help"];
    for (place, expected) in [
        ("|other", "UNRESOLVED"),
        ("tests|tests::a", "UNRESOLVED"),
        ("uses|uses::a", "test_util::help"),
    ] {
        assert_eq!(call(text, &functions, place, "help"), expected, "{place}");
    }
    // Nor the `use` of one function body in another.
    let text = with("fn b() { use super::test_util::*; }");
    assert_eq!(call(&text, &BOTH, "tests|tests::a", "help"), "UNRESOLVED");
}

#[test]
fn a_module_that_is_no_test_shares_the_row_outside_the_tests() {
    let text = "fn run() { fn help() {} }\nmod util { pub fn help() {} }\n\
                mod user { use super::util::help; }\nmod bare { fn b() { help(); } }\n";
    let functions = ["run::help", "help"];
    assert_eq!(call(text, &functions, "user|user::a", "help"), "help");
    assert_eq!(call(text, &functions, "bare|bare::b", "help"), "UNRESOLVED");
}

#[test]
fn a_private_function_is_not_seen_from_a_sibling_module() {
    let text = "pub fn help() {}\nmod test_util { fn help() {} }\n\
                mod tests { use super::*; use super::test_util::*; fn a() { help(); } }\n";
    assert_eq!(call(text, &BOTH, "tests|tests::a", "help"), "help");
    // A module inside sees it, and `pub(self)` is private.
    let text = "pub fn help() {}\nmod test_util { fn help() {} mod sub { use super::*; } }\n\
                mod tests { use super::test_util::*; }\n";
    let found = call(text, &BOTH, "test_util::sub|test_util::sub::a", "help");
    assert_eq!(found, "test_util::help");
    let text = "pub fn help() {}\nmod test_util { pub(self) fn help() {} }\n\
                mod tests { use super::*; use super::test_util::*; }\n";
    assert_eq!(call(text, &BOTH, "tests|tests::a", "help"), "help");
}

#[test]
fn a_way_from_outside_does_not_hide_what_is_private() {
    // `crate::other::a::*` comes first and may not see the private `help`.
    let text = "mod a { pub use super::m::*; }\nmod m { fn help() {} mod sub {\n\
                use crate::other::a::*; use super::*; fn t() { help(); } } }\n";
    let found = call(text, &["m::help"], "m::sub|m::sub::t", "help");
    assert_eq!(found, "m::help");
    // Nor does that way go on to a glob of `m`, which its own `help` goes before.
    let text = "mod a { pub use super::m::*; }\nmod m { fn help() {} pub use crate::far::*; mod sub {\n\
                use crate::other::a::*; use super::*; fn t() { help(); } } }\n";
    let found = call(text, &["m::help"], "m::sub|m::sub::t", "help");
    assert_eq!(found, "m::help");
}

#[test]
fn a_function_with_the_name_of_its_module_holds_only_its_own() {
    let text = "mod util { pub fn help() {} }\n\
                mod parse { fn parse() { use super::util::*; } fn other() { help(); } }\n";
    for (place, expected) in [
        ("parse|parse::parse", "util::help"),
        ("parse|parse::other", "UNRESOLVED"),
    ] {
        assert_eq!(
            call(text, &["util::help"], place, "help"),
            expected,
            "{place}"
        );
    }
}

#[test]
fn a_name_taken_from_another_file_goes_before_a_sibling_module() {
    let uses = "use super::test_util::*; use crate::far::help;";
    assert_eq!(
        call(&with(uses), &BOTH, "tests|tests::a", "help"),
        "far help"
    );
    let text = "mod test_util { pub fn help() {} }\nmod more { use super::test_util::help; }\n\
                mod tests { use crate::far::help; }\n";
    let functions = ["test_util::help"];
    for (place, expected) in [
        ("more|more::a", "test_util::help"),
        ("tests|tests::a", "far help"),
    ] {
        assert_eq!(call(text, &functions, place, "help"), expected, "{place}");
    }
}

#[test]
fn a_glob_of_a_module_without_the_name_does_not_give_it() {
    let tests = "mod tests { use super::test_util::*; fn a() { help(); } }\n";
    for (util, expected) in [
        ("pub fn other() {}", "UNRESOLVED"),
        // Private, so it is for `test_util` alone.
        ("use super::*;", "UNRESOLVED"),
        ("pub use super::*;", "help"),
        ("pub use std::fmt::*;", "UNRESOLVED"),
    ] {
        let text = format!("pub fn help() {{}}\nmod test_util {{ {util} }}\n{tests}");
        let found = call(&text, &["help"], "tests|tests::a", "help");
        assert_eq!(found, expected, "{util}");
    }
    // A macro can bring in what is not seen here.
    let text = "cfg_if! { if #[cfg(unix)] { use crate::far::*; } }\nmod test_util {}\n\
                mod tests { use super::*; use super::test_util::*; }\n";
    for place in ["tests|tests::a", "|a"] {
        assert_eq!(call(text, &[], place, "help"), "far help", "{place}");
    }
    // What a module takes from another file still counts.
    for util in ["pub use crate::far::*;", "pub use crate::far::help;"] {
        let text = format!("mod test_util {{ {util} }}\n{tests}");
        let found = call(&text, &[], "tests|tests::a", "help");
        assert_eq!(found, "far help", "{util}");
    }
}
