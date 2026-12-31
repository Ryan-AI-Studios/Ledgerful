//! What makes two `api_routes` rows one route: method, path with its mount
//! prefix (0882), framework and the registration file (0858). `endpoints` and `affectedFlows` share the rule.

use crate::index::test_mapping::is_test_path;
use std::cmp::Reverse;
use std::collections::HashMap;

/// (method in upper case, path with its mount prefix, framework, file the route is listed under).
pub(crate) type RouteKey = (String, String, String, Option<String>);

/// The columns of a route that say which one it is.
#[derive(Debug, Clone, Copy)]
pub(crate) struct RouteRef<'a> {
    pub(crate) method: &'a str,
    pub(crate) path: &'a str,
    /// Two routers of one file can both have `/`.
    pub(crate) prefix: Option<&'a str>,
    pub(crate) framework: &'a str,
    /// The registration file.
    pub(crate) file: Option<&'a str>,
}

impl RouteRef<'_> {
    fn full_path(&self) -> String {
        format!("{}{}", self.prefix.unwrap_or(""), self.path)
    }
}

const TYPESCRIPT: [&str; 4] = ["ts", "tsx", "mts", "cts"];
const JAVASCRIPT: [&str; 4] = ["js", "jsx", "mjs", "cjs"];
/// Folders that a build writes into.
const BUILD_FOLDERS: [&str; 4] = ["dist", "build", "out", "lib"];

/// The key of each route, in order. A script compiled from a TypeScript file
/// that has the same route is listed under that file. Give all the routes that
/// may be twins: a route alone has no source to find.
pub(crate) fn route_keys(routes: &[RouteRef<'_>]) -> Vec<RouteKey> {
    // A fixture and the product code are never source and script of each other.
    let twins = |route: &RouteRef<'_>, stem: &str, file: &str| {
        (
            route.method.to_uppercase(),
            route.full_path(),
            route.framework.to_string(),
            stem.to_string(),
            is_test_path(file),
        )
    };
    let mut sources: HashMap<_, Vec<&str>> = HashMap::new();
    for route in routes {
        if let Some(file) = route.file
            && let Some((stem, extension)) = stem_and_extension(file)
            && TYPESCRIPT.contains(&extension)
        {
            sources
                .entry(twins(route, stem, file))
                .or_default()
                .push(file);
        }
    }
    routes
        .iter()
        .map(|route| {
            let source = route.file.and_then(|file| {
                let (stem, extension) = stem_and_extension(file)?;
                if !JAVASCRIPT.contains(&extension) {
                    return None;
                }
                source_of(file, sources.get(&twins(route, stem, file))?)
            });
            (
                route.method.to_uppercase(),
                route.full_path(),
                route.framework.to_string(),
                source.or(route.file).map(|file| file.replace('\\', "/")),
            )
        })
        .collect()
}

fn stem_and_extension(file: &str) -> Option<(&str, &str)> {
    let name = file.rsplit(['/', '\\']).next()?;
    name.rsplit_once('.')
}

fn folders(file: &str) -> Vec<&str> {
    let mut parts: Vec<&str> = file.split(['/', '\\']).collect();
    parts.pop();
    parts
}

/// The TypeScript file that `script` was compiled from: one beside it, or, for
/// a script in a build folder, one in the folders that the compiler reads for
/// it. Those are the project that holds the build folder, at most one root
/// folder such as `src`, and the folders of the script behind the build folder.
/// So the script of one service never joins the source of another. Of several,
/// the one with the longest shared folders from the front, then from the back.
fn source_of<'a>(script: &str, sources: &[&'a str]) -> Option<&'a str> {
    let at = folders(script);
    let build = at
        .iter()
        .position(|folder| BUILD_FOLDERS.contains(folder))
        .map(|end| (&at[..end], &at[end + 1..]));
    sources
        .iter()
        .copied()
        .filter(|source| {
            let of = folders(source);
            of == at
                || build.is_some_and(|(project, rest)| {
                    let without_root = project.len() + rest.len();
                    (without_root..=without_root + 1).contains(&of.len())
                        && of.starts_with(project)
                        && of.ends_with(rest)
                })
        })
        .max_by_key(|&source| {
            let of = folders(source);
            let front = of.iter().zip(&at).take_while(|(a, b)| a == b).count();
            let back = of
                .iter()
                .rev()
                .zip(at.iter().rev())
                .take_while(|(a, b)| a == b)
                .count();
            (front, back, Reverse(source))
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The file under which each of `files` is listed, all with one route.
    fn listed(files: &[&str]) -> Vec<String> {
        let routes: Vec<RouteRef<'_>> = files
            .iter()
            .map(|file| RouteRef {
                method: "get",
                path: "/health",
                prefix: None,
                framework: "express",
                file: Some(file),
            })
            .collect();
        route_keys(&routes)
            .into_iter()
            .filter_map(|key| key.3)
            .collect()
    }

    #[test]
    fn each_registration_file_has_its_own_route() {
        let files = ["api/src/index.ts", "worker/src/index.ts", "worker/main.go"];
        assert_eq!(listed(&files), files);
    }

    #[test]
    fn a_route_of_another_router_is_another_route() {
        let route = |prefix| RouteRef {
            method: "GET",
            path: "/",
            prefix,
            framework: "fastapi",
            file: Some("app.py"),
        };
        let keys = route_keys(&[route(Some("/users")), route(Some("/items")), route(None)]);
        let paths: Vec<&str> = keys.iter().map(|key| key.1.as_str()).collect();
        assert_eq!(paths, ["/users/", "/items/", "/"]);
    }

    #[test]
    fn a_compiled_script_is_listed_under_the_source_of_its_service() {
        let files = [
            "a/src/index.ts",
            "b/src/index.ts",
            "a/dist/index.js",
            "b/dist/index.js",
        ];
        assert_eq!(
            listed(&files),
            [
                "a/src/index.ts",
                "b/src/index.ts",
                "a/src/index.ts",
                "b/src/index.ts"
            ]
        );
        // One build folder for both services.
        let files = [
            "a/src/i.ts",
            "b/src/i.ts",
            "dist/a/src/i.js",
            "dist/b/src/i.js",
        ];
        assert_eq!(
            listed(&files),
            ["a/src/i.ts", "b/src/i.ts", "a/src/i.ts", "b/src/i.ts"]
        );
        let files = ["src/routes/x.ts", "dist/routes/x.js"];
        assert_eq!(listed(&files), ["src/routes/x.ts", "src/routes/x.ts"]);
        let files = ["src/server.ts", "dist/server.js"];
        assert_eq!(listed(&files), ["src/server.ts", "src/server.ts"]);
        let files = [r"a\server.ts", r"a\server.js"];
        assert_eq!(listed(&files), ["a/server.ts", "a/server.ts"]);
    }

    #[test]
    fn a_script_of_another_project_keeps_its_route() {
        for files in [
            // A service in plain JavaScript, built or not.
            ["a/src/index.ts", "b/index.js"],
            ["a/src/index.ts", "b/dist/index.js"],
            ["src/index.ts", "b/index.js"],
            // The folders behind the build folder name another service.
            ["api/src/index.ts", "dist/worker/index.js"],
            ["api/src/index.ts", "dist/index.js"],
            // Another name.
            ["src/server.ts", "dist/index.js"],
            // A fixture is no source of a product script, nor the other way.
            ["tests/fixtures/server.ts", "dist/server.js"],
        ] {
            assert_eq!(listed(&files), files);
        }
    }
}
