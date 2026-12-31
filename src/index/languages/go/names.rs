//! What a name means in a Go file (0863): the imports, and the places where a
//! parameter, a variable, a constant or a type of a function has the name.

use super::common::node_text;
use super::facts::receiver_arguments;
use super::receivers::Declarations;
use miette::{IntoDiagnostic, Result};
use std::collections::{HashMap, HashSet};
use tree_sitter::{Node, Parser};

/// One `import` of a file. Blank imports are left out: they bring no name in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct GoImport {
    /// The written alias, `.` for a dot import; `None` when the package's own
    /// name is used.
    pub(crate) alias: Option<String>,
    pub(crate) path: String,
}

#[derive(Debug, Default)]
pub(crate) struct GoNames {
    /// In the order of their paths.
    imports: Vec<GoImport>,
    /// Name -> the byte ranges where it is a local name, sorted and apart.
    local: HashMap<String, Vec<(usize, usize)>>,
    /// A dot import brings names that the file does not write, and a file with
    /// errors may hide a local one.
    unsure: bool,
}

impl GoNames {
    pub(crate) fn read(content: &str) -> Result<Self> {
        let mut parser = Parser::new();
        let language = tree_sitter_go::LANGUAGE;
        parser.set_language(&language.into()).into_diagnostic()?;
        let tree = crate::index::syntax_tree::parse(&mut parser, content)?;
        Ok(Self::of(tree.root_node(), content))
    }

    pub(crate) fn of(root: Node, content: &str) -> Self {
        Self::walk(root, content, None)
    }

    /// [`Self::of`], and what each local name is given (0877).
    pub(crate) fn with_declarations<'t>(root: Node<'t>, content: &str) -> (Self, Declarations<'t>) {
        let mut declared = Declarations::default();
        let names = Self::walk(root, content, Some(&mut declared));
        (names, declared)
    }

    /// The imports alone, without a walk of the functions.
    pub(crate) fn imports_only(root: Node, content: &str) -> Self {
        let mut names = Self::default();
        let mut cursor = root.walk();
        for declaration in root.named_children(&mut cursor) {
            if declaration.kind() != "import_declaration" {
                continue;
            }
            let mut inner = declaration.walk();
            for child in declaration.named_children(&mut inner) {
                if child.kind() == "import_spec" {
                    names.import(child, content);
                    continue;
                }
                let mut specs = child.walk();
                for spec in child.named_children(&mut specs) {
                    if spec.kind() == "import_spec" {
                        names.import(spec, content);
                    }
                }
            }
        }
        names.sort_imports();
        names
    }

    fn sort_imports(&mut self) {
        self.imports
            .sort_by(|a, b| a.path.cmp(&b.path).then(a.alias.cmp(&b.alias)));
    }

    fn walk<'t>(
        root: Node<'t>,
        content: &str,
        mut declared: Option<&mut Declarations<'t>>,
    ) -> Self {
        let mut names = Self::default();
        let mut cursor = root.walk();
        // Without recursion, in the order of the source. With each node, where
        // the block around it starts and ends; `None` outside every function.
        let mut nodes = vec![(root, None::<(usize, usize)>)];
        while let Some((node, scope)) = nodes.pop() {
            names.take(node, scope.map(|scope| scope.1), content);
            if let Some(declared) = declared.as_deref_mut() {
                declared.take(node, scope, content);
            }
            let inner = if opens_scope(node.kind()) {
                Some((node.start_byte(), node.end_byte()))
            } else {
                scope
            };
            let first = nodes.len();
            nodes.extend(node.children(&mut cursor).map(|child| (child, inner)));
            nodes[first..].reverse();
        }
        if let Some(declared) = declared {
            declared.sort();
        }
        names.sort_imports();
        for ranges in names.local.values_mut() {
            ranges.sort_unstable();
            ranges.dedup_by(|next, kept| {
                let joins = next.0 <= kept.1;
                if joins {
                    kept.1 = kept.1.max(next.1);
                }
                joins
            });
        }
        names.unsure = root.has_error() || names.dot_imports().next().is_some();
        names
    }

    fn take(&mut self, node: Node, end: Option<usize>, content: &str) {
        match node.kind() {
            "import_spec" => self.import(node, content),
            "function_declaration" | "method_declaration" | "func_literal" => {
                self.parameters(node, content);
            }
            _ => {}
        }
        // A name of the package is no local one.
        let Some(end) = end else {
            return;
        };
        match node.kind() {
            // From the end of the statement: `x := x.New()` reads the import.
            "short_var_declaration" => {
                if let Some(left) = node.child_by_field_name("left") {
                    self.listed(left, (node.end_byte(), end), content);
                }
            }
            "range_clause" | "receive_statement" if declares(node) => {
                if let Some(left) = node.child_by_field_name("left") {
                    self.listed(left, (node.end_byte(), end), content);
                }
            }
            "var_spec" | "const_spec" => self.named(node, (node.end_byte(), end), content),
            "type_spec" | "type_alias" => self.named(node, (node.start_byte(), end), content),
            "type_switch_statement" => {
                let alias = node.child_by_field_name("alias");
                let value = node.child_by_field_name("value");
                if let (Some(alias), Some(value)) = (alias, value) {
                    self.listed(alias, (value.end_byte(), node.end_byte()), content);
                }
            }
            _ => {}
        }
    }

    fn import(&mut self, node: Node, content: &str) {
        let Some(path) = node.child_by_field_name("path") else {
            return;
        };
        let path = node_text(path, content);
        let path = path.trim_matches(['"', '`']).to_string();
        let name = node.child_by_field_name("name");
        if path.is_empty() || name.is_some_and(|name| name.kind() == "blank_identifier") {
            return;
        }
        let alias = name.map(|name| node_text(name, content));
        self.imports.push(GoImport { alias, path });
    }

    /// The receiver, the parameters, the named results and the type
    /// parameters count in the body.
    fn parameters(&mut self, function: Node, content: &str) {
        let Some(body) = function.child_by_field_name("body") else {
            return;
        };
        let range = (body.start_byte(), body.end_byte());
        // A type parameter counts from the signature on.
        let whole = (function.start_byte(), body.end_byte());
        let mut cursor = function.walk();
        for field in ["type_parameters", "receiver", "parameters", "result"] {
            let range = if field == "type_parameters" {
                whole
            } else {
                range
            };
            let Some(list) = function.child_by_field_name(field) else {
                continue;
            };
            for declaration in list.named_children(&mut cursor) {
                self.named(declaration, range, content);
            }
        }
        // `T` of `func (s *Stack[T])` is a type parameter too.
        if let Some(receiver) = function.child_by_field_name("receiver") {
            for name in receiver_arguments(receiver, content) {
                self.add(name, whole);
            }
        }
    }

    /// The names in the `name` field of a declaration.
    fn named(&mut self, node: Node, range: (usize, usize), content: &str) {
        let mut cursor = node.walk();
        for name in node.children_by_field_name("name", &mut cursor) {
            if name.is_named() {
                self.add(node_text(name, content), range);
            }
        }
    }

    /// The names of the list in front of `:=`.
    fn listed(&mut self, list: Node, range: (usize, usize), content: &str) {
        let mut cursor = list.walk();
        for name in list.named_children(&mut cursor) {
            if name.kind() == "identifier" {
                self.add(node_text(name, content), range);
            }
        }
    }

    fn add(&mut self, name: String, range: (usize, usize)) {
        self.local.entry(name).or_default().push(range);
    }

    /// Whether `name` is a local one at the byte `at`.
    pub(crate) fn is_local(&self, name: &str, at: usize) -> bool {
        self.local.get(name).is_some_and(|ranges| {
            let after = ranges.partition_point(|range| range.0 <= at);
            ranges[..after].last().is_some_and(|range| at < range.1)
        })
    }

    /// The imports that the name `x` can be at the byte `at`: the one with that
    /// alias, else every one without an alias, as only the package says its name.
    pub(crate) fn imports_of(&self, x: &str, at: usize) -> Vec<&GoImport> {
        if self.is_local(x, at) {
            return Vec::new();
        }
        self.imports_named(x)
    }

    /// [`Self::imports_of`] where no local name can hide one, as in a type.
    pub(crate) fn imports_named(&self, x: &str) -> Vec<&GoImport> {
        if x == "." {
            return Vec::new();
        }
        let aliased = |import: &&GoImport| import.alias.as_deref() == Some(x);
        let found: Vec<&GoImport> = self.imports.iter().filter(aliased).collect();
        if !found.is_empty() {
            return found;
        }
        let plain = |import: &&GoImport| import.alias.is_none();
        self.imports.iter().filter(plain).collect()
    }

    /// Whether a name of the file that is no local one can be something that
    /// neither an import nor its folder declares.
    pub(crate) fn unsure(&self) -> bool {
        self.unsure
    }

    /// The paths of the dot imports.
    pub(crate) fn dot_imports(&self) -> impl Iterator<Item = &str> {
        let dot = |import: &&GoImport| import.alias.as_deref() == Some(".");
        let paths = self.imports.iter().filter(dot);
        paths.map(|import| import.path.as_str())
    }
}

/// Adds the words that stand outside every brace and neither follow a `.` nor
/// stand before one or a string. Every name that the file declares for its
/// package is one, also of a `var (..)`, and more can be.
pub(crate) fn top_words(content: &str, words: &mut HashSet<String>) {
    let bytes = content.as_bytes();
    let in_word = |b: u8| b.is_ascii_alphanumeric() || b == b'_' || !b.is_ascii();
    let (mut i, mut depth, mut last) = (0, 0usize, 0);
    let mut word = None;
    while let Some(&b) = bytes.get(i) {
        let rest = &bytes[i..];
        if rest.starts_with(b"//") {
            i += rest.iter().position(|&c| c == b'\n').unwrap_or(rest.len());
            continue;
        }
        if rest.starts_with(b"/*") {
            let end = rest.windows(2).skip(2).position(|pair| pair == b"*/");
            i += end.map_or(rest.len(), |end| end + 4);
            continue;
        }
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if let Some(word) = word.take()
            && !matches!(b, b'.' | b'"' | b'`')
        {
            words.insert(String::from(word));
        }
        let start = i;
        i += 1;
        match b {
            b'{' => depth += 1,
            b'}' => depth = depth.saturating_sub(1),
            b'"' | b'\'' | b'`' => {
                while let Some(&c) = bytes.get(i) {
                    i += if c == b'\\' && b != b'`' { 2 } else { 1 };
                    if c == b {
                        break;
                    }
                }
            }
            _ if in_word(b) => {
                while bytes.get(i).is_some_and(|&c| in_word(c)) {
                    i += 1;
                }
                if depth == 0 && last != b'.' && !b.is_ascii_digit() {
                    word = content.get(start..i);
                }
            }
            _ => {}
        }
        last = b;
    }
    words.extend(word.map(String::from));
}

fn opens_scope(kind: &str) -> bool {
    matches!(
        kind,
        "block"
            | "expression_case"
            | "default_case"
            | "type_case"
            | "communication_case"
            | "if_statement"
            | "for_statement"
            | "expression_switch_statement"
            | "type_switch_statement"
            | "select_statement"
            | "func_literal"
            | "function_declaration"
            | "method_declaration"
    )
}

/// Whether a `range` or a receive makes new names with `:=`.
fn declares(node: Node) -> bool {
    let mut cursor = node.walk();
    node.children(&mut cursor).any(|child| child.kind() == ":=")
}

/// The name that a path suggests for its package: the last part, without a
/// major version as in `yaml.v3` or `redis/v8`.
pub(crate) fn default_package_name(path: &str) -> &str {
    let version = |part: &str| {
        part.strip_prefix('v')
            .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
    };
    let mut parts = path.rsplit('/');
    let mut last = parts.next().unwrap_or(path);
    if version(last) {
        last = parts.next().unwrap_or(last);
    }
    match last.rsplit_once('.') {
        Some((name, end)) if version(end) => name,
        _ => last,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Whether `x` is local at each `@` of `code`.
    fn local_at(code: &str) -> Vec<bool> {
        let mut content = String::from("package p\n");
        let mut marks = Vec::new();
        for (i, part) in code.split('@').enumerate() {
            if i > 0 {
                marks.push(content.len());
            }
            content.push_str(part);
        }
        let names = GoNames::read(&content).unwrap();
        marks.iter().map(|&at| names.is_local("x", at)).collect()
    }

    #[test]
    fn a_local_name_counts_after_its_statement_until_its_block_ends() {
        assert_eq!(
            local_at("func f() { @a(); x := @x.New(); @b() }\nfunc g() { @c() }"),
            [false, false, true, false]
        );
        assert_eq!(
            local_at("func f() { { var x = @x.New(); @a() }; @b() }"),
            [false, true, false]
        );
        assert_eq!(
            local_at("func f() { if x := @x.New(); @ok {} else { @b() }; @c() }"),
            [false, true, true, false]
        );
        assert_eq!(
            local_at("func f() { for _, x := range @x.All() { @a() }; @b() }"),
            [false, true, false]
        );
        assert_eq!(
            local_at("func f(v any) { switch x := @x.Of(v).(type) { case int: @a() }; @b() }"),
            [false, true, false]
        );
        assert_eq!(
            local_at("func f(c chan int) { select { case x := <-c: @a(); default: @b() } }"),
            [true, false]
        );
        assert_eq!(local_at("func f() { const x = 1; @a() }"), [true]);
    }

    #[test]
    fn parameters_hide_in_their_function_only() {
        assert_eq!(local_at("func f(x int) { @a() }"), [true]);
        assert_eq!(local_at("func f(n ...int) (x error) { @a() }"), [true]);
        assert_eq!(local_at("func (x *T) f() { @a() }"), [true]);
        assert_eq!(
            local_at("func f() { _ = func(x int) { @a() }; @b() }"),
            [true, false]
        );
        // The names of a function type and of the package hide nothing.
        assert_eq!(local_at("func f() { var cb func(x int); @a() }"), [false]);
        assert_eq!(local_at("var x = 1\nfunc f() { @a() }"), [false]);
    }

    #[test]
    fn the_names_of_a_package_are_among_its_top_words() {
        let code = r#"package p
import r "m/redis"
// ghost
/* ghost */
var (
    client r.Client
    db, other = open("ghost")
)
var a, b = pool.New(), '{'
const c = `} ghost`
type T struct{ inner int }
func (s *T) Run() { body := 1 }
var last = 1
"#;
        let mut words = HashSet::new();
        top_words(code, &mut words);
        for name in ["client", "db", "other", "a", "b", "c", "T", "Run", "last"] {
            assert!(words.contains(name), "{name}");
        }
        for name in ["r", "pool", "ghost", "inner", "body", "Client"] {
            assert!(!words.contains(name), "{name}");
        }
    }

    #[test]
    fn imports_of_a_name() {
        let names = GoNames::read(
            "package p\nimport (\n a \"m/one\"\n \"m/two\"\n _ \"m/three\"\n . \"m/four\"\n)\n",
        )
        .unwrap();
        let paths = |x: &str| -> Vec<&str> {
            let found = names.imports_of(x, 0);
            found.iter().map(|import| import.path.as_str()).collect()
        };
        assert_eq!(paths("a"), ["m/one"]);
        assert_eq!(paths("other"), ["m/two"]);
        assert!(paths(".").is_empty());
        assert_eq!(names.dot_imports().collect::<Vec<_>>(), ["m/four"]);
        assert_eq!(default_package_name("g.in/yaml.v3"), "yaml");
        assert_eq!(default_package_name("g.com/redis/v8"), "redis");
        assert_eq!(default_package_name("fmt"), "fmt");
    }
}
