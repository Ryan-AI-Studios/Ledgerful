//! The `paths` of a `tsconfig.json` or `jsconfig.json` (0825): which files an
//! aliased import can mean, by the rules of TypeScript. It answers only when it
//! is sure, as a reason rests on it.

use crate::index::resolve::join_path;
use serde_json::{Map, Value};
use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::rc::Rc;

/// The side that the files are read from.
pub(crate) trait Source {
    fn exists(&self, path: &str) -> bool;
    /// `None` when the file cannot be read.
    fn read(&self, path: &str) -> Option<String>;
}

/// The names of a configuration, the one that wins in a folder first.
const CONFIGS: [&str; 2] = ["tsconfig.json", "jsconfig.json"];
/// Files that one `extends` chain can be deep, and can read in all.
const MAX_DEPTH: usize = 8;
const MAX_LINKS: usize = 64;
/// Words that are added to the search for importers.
const MAX_NEEDLES: usize = 300;
/// Configurations that are read for them.
const MAX_CONFIGS: usize = 200;

/// What one configuration file holds of what is asked here.
struct Config {
    paths: Option<Value>,
    base_url: Option<Value>,
    extends: Vec<String>,
}

/// The `paths` that hold for a configuration and its `extends` chain.
struct Effective {
    /// The folder of the configuration, for `${configDir}`.
    root: String,
    /// The folder that targets count from.
    base: String,
    patterns: Map<String, Value>,
}

/// What a chain gave so far. A value comes with the folder of its file.
#[derive(Default)]
struct Walk {
    paths: Option<(Value, String)>,
    base_url: Option<(Value, String)>,
    stack: Vec<String>,
    links: usize,
}

/// Where an entry of `extends` leads.
enum Link {
    File(String),
    Package,
    Unreadable,
    Changed,
}

/// Results by path, so that each file is read and parsed once.
type Cache<T> = RefCell<HashMap<String, Option<Rc<T>>>>;

fn cached<T>(cache: &Cache<T>, key: &str, make: impl FnOnce() -> Option<T>) -> Option<Rc<T>> {
    let known = cache.borrow().get(key).cloned();
    known.unwrap_or_else(|| {
        let made = make().map(Rc::new);
        cache.borrow_mut().insert(key.to_string(), made.clone());
        made
    })
}

pub(crate) struct Aliases<'a> {
    source: &'a dyn Source,
    /// The paths of the change, old and new.
    changed: &'a HashSet<String>,
    /// The configuration of each folder that was asked for.
    nearest: Cache<String>,
    configs: Cache<Config>,
    effective: Cache<Effective>,
    /// The package names that each `package.json` depends on.
    dependencies: Cache<BTreeSet<String>>,
}

impl<'a> Aliases<'a> {
    pub(crate) fn new(source: &'a dyn Source, changed: &'a HashSet<String>) -> Self {
        Self {
            source,
            changed,
            nearest: Cache::default(),
            configs: Cache::default(),
            effective: Cache::default(),
            dependencies: Cache::default(),
        }
    }

    /// What `module` in `importer` stands for by the `paths` of the project:
    /// relative modules that count from the top of the repository, in the order
    /// in which they are tried. `None` when no pattern matches or when it is not
    /// sure.
    pub(crate) fn targets(&self, importer: &str, module: &str) -> Option<Vec<String>> {
        let relative =
            matches!(module, "." | "..") || module.starts_with("./") || module.starts_with("../");
        if relative || module.starts_with('/') {
            return None;
        }
        let folder = folder_of(importer);
        let config = cached(&self.nearest, folder, || self.nearest(importer))?;
        let effective = self.effective(&config)?;
        let (key, written, captured) = matching(&effective.patterns, module)?;
        if self.is_package(importer, module, key == "*") {
            return None;
        }
        let targets = written
            .as_array()?
            .iter()
            .map(|target| {
                let target = target.as_str()?;
                if target.matches('*').count() > 1 {
                    return None;
                }
                let target = match captured {
                    Some(captured) => target.replacen('*', captured, 1),
                    None => target.to_string(),
                };
                let path = place(&effective.base, &effective.root, &target)?;
                let folder = if target.ends_with('/') && !path.is_empty() {
                    "/"
                } else {
                    ""
                };
                Some(format!("./{path}{folder}"))
            })
            .collect::<Option<Vec<_>>>()?;
        (!targets.is_empty()).then_some(targets)
    }

    /// Modules through which a pattern can reach one of the `gone` files and
    /// that do not hold the name of the file, such as `@settings` for `src/env.ts`.
    /// Only for the search of importers.
    pub(crate) fn needles(
        &self,
        files: &BTreeSet<String>,
        gone: &BTreeSet<String>,
    ) -> BTreeSet<String> {
        let mut needles = BTreeSet::new();
        // A Python or Rust file has a path that `without_extension` keeps.
        let gone: Vec<&String> = gone
            .iter()
            .filter(|path| without_extension(path) != path.as_str())
            .collect();
        if gone.is_empty() {
            return needles;
        }
        let configs = files
            .iter()
            .filter(|path| CONFIGS.contains(&path.rsplit('/').next().unwrap_or(path)))
            .take(MAX_CONFIGS);
        for config in configs {
            let Some(effective) = self.effective(config) else {
                continue;
            };
            for (key, targets) in &effective.patterns {
                for target in targets.as_array().into_iter().flatten() {
                    let template = target
                        .as_str()
                        .and_then(|target| place(&effective.base, &effective.root, target));
                    let Some(template) = template else {
                        continue;
                    };
                    for path in &gone {
                        needles.extend(needle(key, without_extension(&template), path));
                    }
                }
            }
        }
        needles.into_iter().take(MAX_NEEDLES).collect()
    }

    /// The configuration at or above the folder of `importer`. `None` also when
    /// the change touches it, or one that could stand in front of it.
    fn nearest(&self, importer: &str) -> Option<String> {
        for folder in above(importer) {
            for name in CONFIGS {
                let path = join_below(folder, name);
                if self.changed.contains(&path) {
                    return None;
                }
                if self.source.exists(&path) {
                    return Some(path);
                }
            }
        }
        None
    }

    fn config(&self, path: &str) -> Option<Rc<Config>> {
        cached(&self.configs, path, || parse(&self.source.read(path)?))
    }

    fn effective(&self, path: &str) -> Option<Rc<Effective>> {
        cached(&self.effective, path, || self.gather(path))
    }

    fn gather(&self, path: &str) -> Option<Effective> {
        let mut walk = Walk::default();
        self.visit(path, &mut walk)?;
        let root = folder_of(path);
        let (paths, holder) = walk.paths?;
        let patterns = paths.as_object()?.clone();
        let base = match walk.base_url {
            Some((Value::String(url), folder)) => place(&folder, root, &url)?,
            Some((Value::Null, _)) | None => holder,
            Some(_) => return None,
        };
        Some(Effective {
            root: root.to_string(),
            base,
            patterns,
        })
    }

    /// Read `path` and then what it extends, the last entry of a list first, so
    /// that the first value found is the one that holds. `None` when there can
    /// be no answer.
    fn visit(&self, path: &str, walk: &mut Walk) -> Option<()> {
        walk.links += 1;
        if walk.links > MAX_LINKS
            || walk.stack.len() >= MAX_DEPTH
            || walk.stack.iter().any(|above| above == path)
            || self.changed.contains(path)
        {
            return None;
        }
        let Some(config) = self.config(path) else {
            // Behind both values it cannot matter.
            return (!walk.stack.is_empty() && walk.paths.is_some() && walk.base_url.is_some())
                .then_some(());
        };
        let folder = folder_of(path);
        if walk.paths.is_none() {
            walk.paths = config
                .paths
                .clone()
                .map(|paths| (paths, folder.to_string()));
        }
        if walk.base_url.is_none() {
            walk.base_url = config.base_url.clone().map(|url| (url, folder.to_string()));
        }
        walk.stack.push(path.to_string());
        for written in config.extends.iter().rev() {
            match self.link(folder, written) {
                Link::File(file) => self.visit(&file, walk)?,
                // A package can hold `paths`. It holds no `baseUrl` for a
                // project, as that would count from inside the package.
                Link::Package if walk.paths.is_some() => {}
                Link::Unreadable if walk.paths.is_some() && walk.base_url.is_some() => {}
                Link::Package | Link::Unreadable | Link::Changed => return None,
            }
        }
        walk.stack.pop();
        Some(())
    }

    fn link(&self, folder: &str, written: &str) -> Link {
        let written = written.replace('\\', "/");
        let relative = written.starts_with("./") || written.starts_with("../");
        if !relative || in_node_modules(&written) {
            return Link::Package;
        }
        let Some(path) = join_path(folder, &written) else {
            return Link::Unreadable;
        };
        let with_json = format!("{path}.json");
        if self.changed.contains(&path) || self.changed.contains(&with_json) {
            Link::Changed
        } else if self.source.exists(&path) {
            Link::File(path)
        } else if !path.ends_with(".json") && self.source.exists(&with_json) {
            Link::File(with_json)
        } else {
            Link::Unreadable
        }
    }

    /// Whether a package from outside can answer to `module` too.
    fn is_package(&self, importer: &str, module: &str, catch_all: bool) -> bool {
        // `*` takes every name, also that of a module of Node.
        if catch_all && !module.contains('/') {
            return true;
        }
        let mut parts = module.split('/');
        let first = parts.next().unwrap_or_default();
        let name = match parts.next() {
            Some(second) if first.starts_with('@') => format!("{first}/{second}"),
            _ => first.to_string(),
        };
        above(importer).any(|folder| {
            let path = join_below(folder, "package.json");
            self.source.exists(&path)
                && cached(&self.dependencies, &path, || {
                    dependency_names(&self.source.read(&path)?)
                })
                .is_none_or(|names| names.contains(&name))
        })
    }
}

/// The JSON of a configuration, which can hold comments, trailing commas and a
/// byte order mark.
fn object_of(text: &str) -> Option<Map<String, Value>> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let value: Value =
        jsonc_parser::parse_to_serde_value(text, &jsonc_parser::ParseOptions::default()).ok()?;
    match value {
        Value::Object(object) => Some(object),
        _ => None,
    }
}

/// `None` when the file cannot be understood.
fn parse(text: &str) -> Option<Config> {
    let object = object_of(text)?;
    let options = match object.get("compilerOptions") {
        None | Some(Value::Null) => None,
        Some(Value::Object(options)) => Some(options),
        Some(_) => return None,
    };
    let extends = match object.get("extends") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::String(one)) => vec![one.clone()],
        Some(Value::Array(list)) => list
            .iter()
            .map(|entry| entry.as_str().map(str::to_string))
            .collect::<Option<Vec<_>>>()?,
        Some(_) => return None,
    };
    Some(Config {
        paths: options.and_then(|options| options.get("paths")).cloned(),
        base_url: options.and_then(|options| options.get("baseUrl")).cloned(),
        extends,
    })
}

fn dependency_names(text: &str) -> Option<BTreeSet<String>> {
    let object = object_of(text)?;
    Some(
        [
            "dependencies",
            "devDependencies",
            "peerDependencies",
            "optionalDependencies",
        ]
        .iter()
        .filter_map(|field| object.get(*field)?.as_object())
        .flat_map(|names| names.keys().cloned())
        .collect(),
    )
}

/// The pattern for `module`, its targets and what its `*` stands for: an exact
/// pattern, else the one with the longest text before the `*`.
fn matching<'p, 'm>(
    patterns: &'p Map<String, Value>,
    module: &'m str,
) -> Option<(&'p str, &'p Value, Option<&'m str>)> {
    if !module.contains('*')
        && let Some((key, targets)) = patterns.get_key_value(module)
    {
        return Some((key, targets, None));
    }
    let mut best: Option<(usize, &str, &Value, &str)> = None;
    for (key, targets) in patterns {
        let Some((prefix, suffix)) = key.split_once('*') else {
            continue;
        };
        if suffix.contains('*') || best.is_some_and(|(length, ..)| prefix.len() <= length) {
            continue;
        }
        let captured = module
            .strip_prefix(prefix)
            .and_then(|rest| rest.strip_suffix(suffix));
        if let Some(captured) = captured {
            best = Some((prefix.len(), key, targets, captured));
        }
    }
    best.map(|(_, key, targets, captured)| (key, targets, Some(captured)))
}

/// A path from the top of the repository for `written` in `folder`. `None` when
/// it is outside the repository, in `node_modules`, or not understood.
fn place(folder: &str, root: &str, written: &str) -> Option<String> {
    let written = written.replace('\\', "/");
    let (folder, relative) = match written.strip_prefix("${configDir}") {
        Some(rest) => (root, rest.trim_start_matches('/')),
        None => (folder, written.as_str()),
    };
    let drive = relative.as_bytes().get(1) == Some(&b':');
    if relative.starts_with('/') || drive || relative.contains("${") {
        return None;
    }
    join_path(folder, relative).filter(|path| !in_node_modules(path))
}

fn without_extension(path: &str) -> &str {
    let Some((stem, extension)) = path.rsplit_once('.') else {
        return path;
    };
    match extension {
        "ts" | "tsx" | "mts" | "cts" | "js" | "jsx" | "mjs" | "cjs" => {
            stem.strip_suffix(".d").unwrap_or(stem)
        }
        _ => path,
    }
}

/// The module that leads to `gone` through the pattern `key` with the target
/// `template`, when the search by the name of the file would miss it.
fn needle(key: &str, template: &str, gone: &str) -> Option<String> {
    let path = without_extension(gone);
    let name = path.rsplit('/').next().unwrap_or(path);
    let folder = path.strip_suffix("/index");
    std::iter::once(path).chain(folder).find_map(|path| {
        let module = match template.split_once('*') {
            Some((prefix, suffix)) => {
                let captured = path.strip_prefix(prefix)?.strip_suffix(suffix)?;
                key.replacen('*', captured, 1)
            }
            None if path == template => key.split('*').next().unwrap_or_default().to_string(),
            None => return None,
        };
        (!module.is_empty() && !module.contains(name)).then_some(module)
    })
}

fn in_node_modules(path: &str) -> bool {
    path.split('/').any(|part| part == "node_modules")
}

/// The folder of `path`; empty at the top of the repository.
fn folder_of(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(folder, _)| folder)
}

/// The folder of `path` and each folder above it.
fn above(path: &str) -> impl Iterator<Item = &str> {
    std::iter::successors(Some(folder_of(path)), |folder| {
        (!folder.is_empty()).then(|| folder_of(folder))
    })
}

fn join_below(folder: &str, name: &str) -> String {
    if folder.is_empty() {
        name.to_string()
    } else {
        format!("{folder}/{name}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    struct Files(BTreeMap<&'static str, &'static str>);

    impl Source for Files {
        fn exists(&self, path: &str) -> bool {
            self.0.contains_key(path)
        }

        fn read(&self, path: &str) -> Option<String> {
            self.0.get(path).map(|text| (*text).to_string())
        }
    }

    struct Case {
        name: &'static str,
        files: &'static [(&'static str, &'static str)],
        module: &'static str,
        /// Empty for no answer.
        expected: &'static [&'static str],
    }

    const AT: &str = r#"{"compilerOptions":{"paths":{"@/*":["./src/*"]}}}"#;

    fn run(cases: &[Case]) {
        for case in cases {
            let files = Files(case.files.iter().copied().collect());
            let changed = HashSet::new();
            let found = Aliases::new(&files, &changed)
                .targets("web/src/b.ts", case.module)
                .unwrap_or_default();
            assert_eq!(found, case.expected, "{}", case.name);
        }
    }

    #[test]
    fn a_configuration_is_read_as_typescript_reads_it() {
        run(&[
            Case {
                name: "comments, trailing commas, byte order mark",
                files: &[(
                    "web/tsconfig.json",
                    "\u{feff}{\n  // a\n  \"compilerOptions\": {\n    /* b */\n    \
                     \"paths\": { \"@/*\": [\"./src/*\",], },\n  },\n  \
                     \"include\": [\"**/*.ts\"],\n}\n",
                )],
                module: "@/lib/a",
                expected: &["./web/src/lib/a"],
            },
            Case {
                name: "jsconfig",
                files: &[("jsconfig.json", AT)],
                module: "@/a",
                expected: &["./src/a"],
            },
            Case {
                name: "tsconfig wins over jsconfig",
                files: &[("web/jsconfig.json", AT), ("web/tsconfig.json", "{}")],
                module: "@/a",
                expected: &[],
            },
            Case {
                name: "one that cannot be parsed stops the search",
                files: &[
                    ("web/tsconfig.json", "{ \"compilerOptions\": "),
                    ("web/jsconfig.json", AT),
                    ("tsconfig.json", AT),
                ],
                module: "@/a",
                expected: &[],
            },
            Case {
                name: "extends string without .json",
                files: &[
                    ("web/tsconfig.json", r#"{"extends":"../base"}"#),
                    ("base.json", AT),
                ],
                module: "@/a",
                expected: &["./src/a"],
            },
            Case {
                name: "the last of a list wins",
                files: &[
                    (
                        "web/tsconfig.json",
                        r#"{"extends":["./a.json","./b.json"]}"#,
                    ),
                    (
                        "web/a.json",
                        r#"{"compilerOptions":{"paths":{"@/*":["a/*"]}}}"#,
                    ),
                    (
                        "web/b.json",
                        r#"{"compilerOptions":{"paths":{"@/*":["b/*"]}}}"#,
                    ),
                ],
                module: "@/x",
                expected: &["./web/b/x"],
            },
            Case {
                name: "own paths replace all inherited ones",
                files: &[
                    (
                        "web/tsconfig.json",
                        r#"{"extends":"../base.json","compilerOptions":{"paths":{"~/*":["*"]}}}"#,
                    ),
                    ("base.json", AT),
                ],
                module: "@/a",
                expected: &[],
            },
            Case {
                name: "a package can hold paths",
                files: &[("web/tsconfig.json", r#"{"extends":"@tsconfig/next"}"#)],
                module: "@/a",
                expected: &[],
            },
            Case {
                name: "a package behind own paths",
                files: &[(
                    "web/tsconfig.json",
                    r#"{"extends":"@tsconfig/next","compilerOptions":{"paths":{"@/*":["src/*"]}}}"#,
                )],
                module: "@/a",
                expected: &["./web/src/a"],
            },
            Case {
                name: "a package in front of the paths",
                files: &[
                    ("web/tsconfig.json", r#"{"extends":["./a.json","pkg"]}"#),
                    ("web/a.json", AT),
                ],
                module: "@/a",
                expected: &[],
            },
            Case {
                name: "a cycle",
                files: &[
                    ("web/tsconfig.json", r#"{"extends":"./a.json"}"#),
                    ("web/a.json", r#"{"extends":"./tsconfig.json"}"#),
                ],
                module: "@/a",
                expected: &[],
            },
            Case {
                name: "baseUrl of one file, paths of another",
                files: &[
                    (
                        "web/tsconfig.json",
                        r#"{"extends":"../base.json","compilerOptions":{"baseUrl":"app"}}"#,
                    ),
                    ("base.json", AT),
                ],
                module: "@/a",
                expected: &["./web/app/src/a"],
            },
            Case {
                name: "configDir",
                files: &[
                    ("web/tsconfig.json", r#"{"extends":"../base.json"}"#),
                    (
                        "base.json",
                        r#"{"compilerOptions":{"paths":{"@/*":["${configDir}/x/*"]}}}"#,
                    ),
                ],
                module: "@/a",
                expected: &["./web/x/a"],
            },
        ]);
    }

    #[test]
    fn a_pattern_is_chosen_as_typescript_chooses_it() {
        const MANY: &str = r#"{"compilerOptions":{"paths":{
            "@/*":["src/*"],
            "@/ui/*":["ui/*","old-ui/*"],
            "@/ui/one":["one.ts"],
            "@out/*":["../../*"],
            "@dep/*":["node_modules/dep/*"],
            "@abs/*":["/abs/*"],
            "*":["types/*"]
        }}}"#;
        const FILES: &[(&str, &str)] = &[
            ("web/tsconfig.json", MANY),
            (
                "web/package.json",
                r#"{"dependencies":{"react":"1","@scope/pkg":"1"}}"#,
            ),
        ];
        let case = |name, module, expected| Case {
            name,
            files: FILES,
            module,
            expected,
        };
        run(&[
            case("prefix", "@/a", &["./web/src/a"]),
            case(
                "longest prefix, several targets",
                "@/ui/two",
                &["./web/ui/two", "./web/old-ui/two"],
            ),
            case("exact", "@/ui/one", &["./web/one.ts"]),
            case("outside the repository", "@out/a", &[]),
            case("in node_modules", "@dep/a", &[]),
            case("an absolute target", "@abs/a", &[]),
            case("catch-all", "lib/a", &["./web/types/lib/a"]),
            case("catch-all, one word", "fs", &[]),
            case("a dependency", "react/jsx-runtime", &[]),
            case("a scoped dependency", "@scope/pkg/x", &[]),
            case("relative", "./a", &[]),
        ]);
    }

    #[test]
    fn a_configuration_in_the_change_gives_no_answer() {
        let files = Files(
            [
                ("web/tsconfig.json", r#"{"extends":"../base.json"}"#),
                ("base.json", AT),
            ]
            .into_iter()
            .collect(),
        );
        // The last one is a nearer configuration that the change deleted.
        for path in ["web/tsconfig.json", "base.json", "web/src/tsconfig.json"] {
            let changed = HashSet::from([path.to_string()]);
            let found = Aliases::new(&files, &changed).targets("web/src/b.ts", "@/a");
            assert_eq!(found, None, "{path}");
        }
    }

    #[test]
    fn an_alias_without_the_name_of_the_file_is_searched_for() {
        let files = Files(
            [(
                "tsconfig.json",
                r#"{"compilerOptions":{"paths":{"@settings":["src/env.ts"],"@env":["src/env.ts"],"@m/*":["mods/*/main"],"@/*":["src/*"]}}}"#,
            )]
            .into_iter()
            .collect(),
        );
        let changed = HashSet::new();
        let all = BTreeSet::from(["tsconfig.json".to_string()]);
        let gone = BTreeSet::from(["mods/cart/main.ts".to_string(), "src/env.ts".to_string()]);
        let needles = Aliases::new(&files, &changed).needles(&all, &gone);
        // The search for `env` finds `@env` already.
        assert_eq!(
            needles,
            BTreeSet::from(["@m/cart".to_string(), "@settings".to_string()])
        );
    }
}
