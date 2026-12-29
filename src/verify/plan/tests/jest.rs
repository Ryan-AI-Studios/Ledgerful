//! Planner tests for Jest projects (0700). No test here starts Jest.

use super::*;
use crate::verify::plan::node::{Host, plan_fast_steps_for_host};

const JEST_PKG: &str = "{\"scripts\":{\"test\":\" jest \"}}\n";

const JEST_NOT_INSTALLED: &str = "Jest is not installed in node_modules at the repository root (node_modules/jest/package.json must name jest and give a version written MAJOR.MINOR.PATCH, and node_modules/jest/bin/jest.js must exist), so fast scope cannot start it (install the project's dependencies)";

#[cfg(unix)]
const JEST_OUTSIDE: &str = "the installed Jest (node_modules/jest) resolves to a place outside the repository, which fast scope does not start";

const JEST_WINDOWS: &str = "fast scope does not plan Jest on a Windows host: Jest on Windows can match a changed file as a test-name pattern instead of finding its related tests, and a passing run would not show it";

const JEST_OTHER_HOST: &str = "fast scope plans Jest only on Linux, the only host where its run and its report were both observed";

const JEST_NOTHING: &str = "no Node source or test file to run among the changed paths";

fn jest_fixture(
    package: &str,
    version: &str,
    files: &[&str],
) -> (tempfile::TempDir, camino::Utf8PathBuf) {
    let installed = format!("{{\"name\":\"jest\",\"version\":\"{version}\"}}\n");
    let mut entries = vec![
        ("package.json", package),
        ("node_modules/jest/package.json", installed.as_str()),
        (
            "node_modules/jest/bin/jest.js",
            "throw new Error(\"the real Jest must not run\");\n",
        ),
    ];
    entries.extend(files.iter().map(|path| (*path, "// x\n")));
    foreign_fixture(&entries)
}

fn jest_steps(
    root: &camino::Utf8Path,
    changes: Vec<ChangedFile>,
    host: Host,
    cwd: &Path,
) -> Result<Vec<VerificationStep>, String> {
    let packet = ImpactPacket {
        changes,
        ..ImpactPacket::default()
    };
    plan_fast_steps_for_host(&packet, root.as_std_path(), host, cwd, None)
}

fn jest_on_linux(
    root: &camino::Utf8Path,
    changes: Vec<ChangedFile>,
) -> Result<Vec<VerificationStep>, String> {
    jest_steps(root, changes, Host::Linux, root.as_std_path())
}

fn assert_jest_err(result: Result<Vec<VerificationStep>, String>, trigger: &str, label: &str) {
    match result {
        Ok(steps) => panic!("{label}: expected a refusal, got plan: {steps:?}"),
        Err(error) => assert_eq!(error, format!("{trigger}; {NODE_REMEDY}"), "{label}"),
    }
}

#[test]
fn jest_fast_plans_one_exact_run_per_changed_file() {
    let files = [
        "src/d.tsx",
        "src/a.ts",
        "lib/c.mjs",
        "src/a.test.ts",
        "src/e.js",
        "README.md",
    ];
    let (_tmp, root) = jest_fixture(JEST_PKG, "30.5.2", &files);
    let steps = jest_on_linux(&root, vec![node_change("src/a.ts")]).expect("one file");
    assert_eq!(steps.len(), 1, "{steps:?}");
    assert_eq!(
        steps[0].command,
        "node node_modules/jest/bin/jest.js --ci --no-watchman --passWithNoTests=false --coverage=false --lastCommit=false --listTests=false --onlyFailures=false --watchAll=false --testNamePattern= --testFailureExitCode=1 --json --outputFile=.ledgerful/tmp/runner-reports/jest-1.json --findRelatedTests src/a.ts"
    );
    assert_eq!(
        steps[0].description,
        "Scoped: jest --findRelatedTests src/a.ts"
    );
    assert_eq!(steps[0].timeout_secs, 100);
    assert!(!steps[0].shell);
    assert_eq!(steps[0].budget_source.as_deref(), Some("auto"));

    let mut changes: Vec<ChangedFile> = files[..4].iter().map(|path| node_change(path)).collect();
    changes.push(node_change("README.md"));
    let steps = jest_on_linux(&root, changes.clone()).expect("four files");
    let shown: Vec<(&str, bool)> = steps
        .iter()
        .zip(1..)
        .map(|(step, ordinal)| {
            let file = step.command.rsplit(' ').next().unwrap_or("");
            let report = format!("runner-reports/jest-{ordinal}.json --findRelatedTests ");
            (file, step.command.contains(&report))
        })
        .collect();
    assert_eq!(
        shown,
        [
            ("lib/c.mjs", true),
            ("src/a.test.ts", true),
            ("src/a.ts", true),
            ("src/d.tsx", true)
        ]
    );

    changes.push(node_change("src/e.js"));
    assert_jest_err(
        jest_on_linux(&root, changes),
        "too many changed files for one Jest run each (5 files, limit 4)",
        "five files",
    );
}

#[test]
fn jest_fast_plans_on_linux_only_and_names_the_host_last() {
    let (_tmp, root) = jest_fixture(JEST_PKG, "30.5.2", &["src/a.js"]);
    for (host, refusal) in [
        (Host::Linux, None),
        (Host::Windows, Some(JEST_WINDOWS)),
        (Host::Other, Some(JEST_OTHER_HOST)),
    ] {
        let at = |path: &str| jest_steps(&root, vec![node_change(path)], host, root.as_std_path());
        let label = format!("{host:?}");
        match refusal {
            None => assert_eq!(at("src/a.js").expect("Linux plans").len(), 1),
            Some(text) => assert_jest_err(at("src/a.js"), text, &label),
        }
        assert_jest_err(
            at("src/gone.js"),
            "changed Node file(s) that are deleted, renamed away or not regular files, so Jest cannot find the tests that import them: src/gone.js",
            &label,
        );
    }
}

#[test]
fn jest_fast_version_and_install_table() {
    let at = |version: &str| {
        let (tmp, root) = jest_fixture(JEST_PKG, version, &["src/a.js"]);
        let result = jest_on_linux(&root, vec![node_change("src/a.js")]);
        drop(tmp);
        result
    };
    for version in ["28.0.0", "28.1.3", "29.7.0", "30.0.0", "30.5.2"] {
        assert!(at(version).is_ok(), "{version}");
    }
    for version in ["27.5.1", "30.5.3", "31.0.0"] {
        assert_jest_err(
            at(version),
            &format!(
                "the installed Jest is version {version}; fast scope plans Jest 28.0.0 to 30.5.2 only (five releases were tried, and other releases have not been checked)"
            ),
            version,
        );
    }
    for version in ["30.5.2-rc.1", "30.5", "v30.5.2", ""] {
        assert_jest_err(at(version), JEST_NOT_INSTALLED, version);
    }
    type Change = fn(&Path);
    let changes: [(&str, Change); 3] = [
        ("removed", |root| {
            fs::remove_dir_all(root.join("node_modules/jest")).unwrap()
        }),
        ("another package", |root| {
            fs::write(
                root.join("node_modules/jest/package.json"),
                "{\"name\":\"other\",\"version\":\"30.5.2\"}\n",
            )
            .unwrap()
        }),
        ("no program", |root| {
            fs::remove_file(root.join("node_modules/jest/bin/jest.js")).unwrap()
        }),
    ];
    for (label, change) in changes {
        let (_tmp, root) = jest_fixture(JEST_PKG, "30.5.2", &["src/a.js"]);
        change(root.as_std_path());
        assert_jest_err(
            jest_on_linux(&root, vec![node_change("src/a.js")]),
            JEST_NOT_INSTALLED,
            label,
        );
    }
}

#[test]
fn jest_fast_refusal_table_and_order() {
    let files = [
        "src/a.js",
        "src/$b.js",
        "pkg/package.json",
        "pkg/c.js",
        "jest.config.js",
        "docs/a.md",
    ];
    let (_tmp, root) = jest_fixture(JEST_PKG, "29.7.0", &files);
    let unowned = |list: &str| {
        format!("changed path(s) outside what fast scope covers on a Node project: {list}")
    };
    let config = |list: &str| {
        format!(
            "changed Jest or Babel configuration file(s) that change how every test runs, which fast scope cannot judge: {list}"
        )
    };
    let missing = |list: &str| {
        format!(
            "changed Node file(s) that are deleted, renamed away or not regular files, so Jest cannot find the tests that import them: {list}"
        )
    };
    let manifest = "changed package manifest or lockfile(s) that can change which tests run or what they load, which fast scope cannot judge: package.json".to_string();
    let special = "changed Node path(s) contain characters that node or the command line may treat specially: src/$b.js".to_string();
    // Each row leaves out the first path of the row before it.
    let order = [
        "src/x.vue",
        "package.json",
        "jest.config.js",
        "src/$b.js",
        "pkg/c.js",
        "src/gone.js",
        "docs/a.md",
    ];
    let reasons = [
        unowned("src/x.vue"),
        manifest,
        config("jest.config.js"),
        special,
        format!("{NODE_NESTED}: pkg/c.js"),
        missing("src/gone.js"),
        JEST_NOTHING.to_string(),
    ];
    for (index, reason) in reasons.iter().enumerate() {
        let changes = order[index..]
            .iter()
            .map(|path| node_change(path))
            .collect();
        assert_jest_err(jest_on_linux(&root, changes), reason, order[index]);
    }

    for name in [
        "jest.config.ts",
        "jest.config.ci.js",
        "jest.unit.config.cjs",
        "jest.setup.js",
        "babel.config.js",
        "jest.config.json",
        "babel.config.json",
        ".babelrc",
        ".babelrc.js",
        "src/.babelrc.json",
    ] {
        assert_jest_err(
            jest_on_linux(&root, vec![node_change(name)]),
            &config(name),
            name,
        );
    }
    for name in [
        "node_modules/x/.babelrc",
        ".hidden/jest.config.json",
        "src/types.d.ts",
        "tsconfig.json",
    ] {
        assert_jest_err(
            jest_on_linux(&root, vec![node_change(name)]),
            &unowned(name),
            name,
        );
    }

    // A test that is gone needs no run.
    for gone in [
        "src/a.test.js",
        "src/a.spec.tsx",
        "src/__tests__/a.js",
        "src/__tests__/spec.js",
    ] {
        let steps = jest_on_linux(
            &root,
            vec![py_change(gone, "Deleted", None), node_change("src/a.js")],
        )
        .expect(gone);
        assert_eq!(steps.len(), 1, "{gone}: {steps:?}");
        assert_jest_err(
            jest_on_linux(&root, vec![py_change(gone, "Deleted", None)]),
            JEST_NOTHING,
            gone,
        );
    }
    for old in ["src/o.js", "test.js", "src/spec.ts"] {
        assert_jest_err(
            jest_on_linux(&root, vec![py_change("src/a.js", "Renamed", Some(old))]),
            &missing(old),
            old,
        );
    }
    // `spec.js` can be a module that a test imports.
    for near in [
        "src/latest.js",
        "src/tests.js",
        "src/test.a.js",
        "lib/spec.js",
        "test.js",
    ] {
        assert_jest_err(
            jest_on_linux(
                &root,
                vec![py_change(near, "Deleted", None), node_change("src/a.js")],
            ),
            &missing(near),
            near,
        );
    }

    for (package, reason) in [
        (
            "{\"scripts\":{\"test\":\"jest\",\"pretest\":\"x\"}}\n",
            NODE_LIFECYCLE,
        ),
        ("{\"scripts\":{\"test\":\"jest --ci\"}}\n", NODE_NO_RUNNER),
        ("{\"scripts\":{\"test\":\"npx jest\"}}\n", NODE_NO_RUNNER),
        (
            "{\"scripts\":{\"test\":\"jest && eslint .\"}}\n",
            NODE_NO_RUNNER,
        ),
    ] {
        let (_tmp, root) = jest_fixture(package, "30.5.2", &["src/a.js"]);
        assert_jest_err(
            jest_on_linux(&root, vec![node_change("src/a.js")]),
            reason,
            package,
        );
    }
}

fn jest_files(result: Result<Vec<VerificationStep>, String>) -> Vec<String> {
    result
        .expect("planned")
        .iter()
        .map(|step| step.command.rsplit(' ').next().unwrap_or("").to_string())
        .collect()
}

#[test]
fn jest_fast_plans_renamed_tests_and_a_new_file_under_an_old_name() {
    let (_tmp, root) = jest_fixture(JEST_PKG, "30.5.2", &["calculator.test.js"]);
    let renamed = |old| vec![py_change("calculator.test.js", "Renamed", Some(old))];
    assert_eq!(
        jest_files(jest_on_linux(&root, renamed("sum.test.js"))),
        ["calculator.test.js"]
    );
    for test in [
        "src/__tests__/jest.setup.test.js",
        "src/jest.config.spec.js",
    ] {
        let (_tmp, root) = jest_fixture(JEST_PKG, "30.5.2", &[test]);
        assert_eq!(
            jest_files(jest_on_linux(&root, vec![node_change(test)])),
            [test]
        );
    }
    let (_tmp, root) = jest_fixture(JEST_PKG, "30.5.2", &["src/a.js", "src/b.js"]);
    let renamed = py_change("src/b.js", "Renamed", Some("src/a.js"));
    assert_eq!(
        jest_files(jest_on_linux(&root, vec![renamed])),
        ["src/a.js", "src/b.js"]
    );
}

/// Linux tells `D.ts` from `d.ts`; the planner compares names as Jest does.
#[test]
fn jest_fast_compares_names_with_their_letter_case() {
    for name in ["src/grade.D.ts", "Node_Modules/a.js", "src/Jest.Config.js"] {
        let (_tmp, root) = jest_fixture(JEST_PKG, "30.5.2", &[name]);
        assert_eq!(
            jest_files(jest_on_linux(&root, vec![node_change(name)])),
            [name]
        );
    }
}

#[test]
fn jest_fast_is_planned_only_from_the_repository_root() {
    let (_tmp, root) = jest_fixture(JEST_PKG, "30.5.2", &["src/a.js"]);
    let nested = root.as_std_path().join("src");
    let shown_root = dunce::canonicalize(root.as_std_path()).unwrap();
    let shown_nested = dunce::canonicalize(&nested).unwrap();
    assert_jest_err(
        jest_steps(&root, vec![node_change("src/a.js")], Host::Linux, &nested),
        &format!(
            "ledgerful verify is running from {}, not from the repository root {root}; fast scope starts Jest in the folder it was launched from, so it plans Jest only when launched from the repository root (run it from {root})",
            shown_nested.display(),
            root = shown_root.display()
        ),
        "nested launch",
    );
}

#[cfg(unix)]
#[test]
fn jest_fast_refuses_linked_installs_and_backslash_names() {
    use std::os::unix::fs::symlink;
    let (tmp, root) = jest_fixture(JEST_PKG, "30.5.2", &["src/a.js", "src\\b.js"]);
    let error = jest_on_linux(&root, vec![node_change("src\\b.js")]);
    assert_jest_err(
        error,
        "changed Node path(s) contain characters that node or the command line may treat specially: src\\b.js",
        "backslash name",
    );
    let outside = tempfile::tempdir().unwrap();
    let link = root.as_std_path().join("node_modules/jest");
    let copy = outside.path().join("jest");
    fs::create_dir_all(copy.join("bin")).unwrap();
    for name in ["package.json", "bin/jest.js"] {
        fs::copy(link.join(name), copy.join(name)).unwrap();
    }
    fs::remove_dir_all(&link).unwrap();
    symlink(&copy, &link).unwrap();
    assert_jest_err(
        jest_on_linux(&root, vec![node_change("src/a.js")]),
        JEST_OUTSIDE,
        "linked install",
    );
    drop(tmp);
}

/// 0840: a changed `.gitignore` changes neither the files nor the command.
#[test]
fn jest_fast_git_ignore_beside_a_source_changes_nothing() {
    let (_tmp, root) = jest_fixture(JEST_PKG, "30.5.2", &["src/a.js", ".gitignore"]);
    let source = jest_on_linux(&root, vec![node_change("src/a.js")]).expect("source alone");
    let both = jest_on_linux(
        &root,
        vec![node_change("src/a.js"), node_change(".gitignore")],
    );
    assert_eq!(both, Ok(source));
}
