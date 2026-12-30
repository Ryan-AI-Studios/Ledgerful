//! Planner tests for Mocha projects (0702). In a file of their own because the
//! embedded scan refuses a Rust source over 512 KB.

use super::*;
use crate::verify::plan::node::{Host, plan_fast_steps_for_host};

// ---- 0702: pin today's behaviour before Mocha support ----

fn mocha_fixture(
    package: &str,
    version: &str,
    files: &[&str],
) -> (tempfile::TempDir, camino::Utf8PathBuf) {
    let mut entries: Vec<(String, String)> = vec![
        ("package.json".to_string(), package.to_string()),
        (
            "node_modules/mocha/package.json".to_string(),
            format!("{{\"name\":\"mocha\",\"version\":\"{version}\"}}\n"),
        ),
        (
            "node_modules/mocha/bin/mocha.js".to_string(),
            "throw new Error(\"the real Mocha must not run\");\n".to_string(),
        ),
    ];
    entries.extend(
        files
            .iter()
            .map(|path| ((*path).to_string(), "// x\n".to_string())),
    );
    let pairs: Vec<(&str, &str)> = entries
        .iter()
        .map(|(path, body)| (path.as_str(), body.as_str()))
        .collect();
    foreign_fixture(&pairs)
}

#[test]
fn mocha_pin_other_test_scripts_stay_refused() {
    for script in [
        "mocha --recursive",
        "mocha test",
        "mocha 'test/**/*.js'",
        "npx mocha",
        "mocha && eslint .",
        "NODE_ENV=test mocha",
        "cross-env CI=1 mocha",
        "mocha --config ci.json",
        "nyc mocha",
        "mocha  --exit",
        "_mocha",
    ] {
        let package = format!("{{\"scripts\":{{\"test\":\"{script}\"}}}}");
        let (_tmp, root) = mocha_fixture(&package, "12.0.3", &["src/a.js", "test/a.test.js"]);
        let plan = deno_plan(
            &root,
            vec![node_change("src/a.js")],
            &node_script_profile(),
            false,
        );
        assert_node_refused(&plan, NODE_NO_RUNNER, script);
    }
}

#[test]
fn mocha_pin_node_test_classification_not_widened() {
    let (_tmp_spec, root_spec) = foreign_fixture(&[
        ("package.json", NODE_PKG_TEST),
        ("src/a.js", "// x\n"),
        ("src/a.spec.js", "// x\n"),
    ]);
    let plan = node_plan(&root_spec, vec![node_change("src/a.js")]);
    assert_node_refused(
        &plan,
        &node_no_test_trigger("src/a.js"),
        "only spec beside source",
    );

    let (_tmp_helper, root_helper) = foreign_fixture(&[
        ("package.json", NODE_PKG_TEST),
        ("test/helper.js", "// x\n"),
    ]);
    let plan = node_plan(&root_helper, vec![node_change("test/helper.js")]);
    assert!(!plan.refused, "{plan:?}");
    assert_eq!(plan.fallback_reason, None, "{plan:?}");
    assert_eq!(
        commands(&plan),
        vec!["node --test test/helper.js"],
        "{plan:?}"
    );

    let (_tmp_mirror, root_mirror) = foreign_fixture(&[
        ("package.json", NODE_PKG_TEST),
        ("src/a.js", "// x\n"),
        ("test/a.test.js", "// x\n"),
    ]);
    let plan = node_plan(&root_mirror, vec![node_change("src/a.js")]);
    // 0846: `node --test` takes the mirrored test too.
    assert!(!plan.refused, "only mirrored test: {plan:?}");
    assert_eq!(
        commands(&plan),
        vec!["node --test test/a.test.js"],
        "{plan:?}"
    );
}

#[test]
fn mocha_pin_full_and_shared_plans() {
    let package =
        "{\"scripts\":{\"test\":\"mocha\",\"lint\":\"x\",\"test:ci\":\"x\",\"build\":\"x\"}}\n";
    let profile = node_profile();
    let want = [
        "git diff --cached --check",
        "git diff --check",
        "npm run build",
        "npm run lint",
        "npm run test:ci",
    ];

    let (_tmp_a, root_a) = mocha_fixture(package, "12.0.3", &["src/a.js"]);
    let plan = deno_plan(&root_a, vec![node_change("src/a.js")], &profile, true);
    assert!(!plan.refused, "{plan:?}");
    assert_eq!(node_sorted_commands(&plan), want, "{plan:?}");
    for command in commands(&plan) {
        assert!(!command.contains("mocha"), "{command}");
        assert_ne!(command, "npm run test", "{plan:?}");
    }

    let (_tmp_b, root_b) = mocha_fixture(
        package,
        "12.0.3",
        &["src/a.js", "package-lock.json", "yarn.lock"],
    );
    let detected = crate::platform::repository::detect_repository(root_b.as_std_path());
    assert_eq!(
        detected.node.as_ref().map(|node| &node.package_manager),
        Some(&crate::platform::repository::NodePackageManager::Ambiguous),
        "(b): {detected:?}"
    );
    let full = py_full_plan(
        &root_b,
        &detected,
        &Rules::default(),
        &crate::config::model::VerifyConfig::default(),
        &[],
    );
    assert_eq!(commands(&full), PY_FULL_G2.to_vec(), "(b): {full:?}");

    let (_tmp_c, root_c) = mocha_fixture(
        package,
        "12.0.3",
        &["src/config/settings.js", "src/config/settings.test.js"],
    );
    let plan = deno_plan(
        &root_c,
        deno_changes(&["src/config/settings.js"]),
        &profile,
        false,
    );
    assert!(!plan.refused, "{plan:?}");
    assert_eq!(
        plan.fallback_reason,
        Some(pinned_running_full("shared infrastructure touched")),
        "{plan:?}"
    );
    let full = py_full_plan(
        &root_c,
        &profile,
        &Rules::default(),
        &crate::config::model::VerifyConfig::default(),
        &[],
    );
    assert_eq!(commands(&plan), commands(&full), "{plan:?}");
    for command in commands(&plan) {
        assert!(!command.contains("mocha"), "{command}");
    }
}

#[test]
fn mocha_pin_documents_and_foreign_markers() {
    let package = "{\"scripts\":{\"test\":\"mocha\"}}\n";
    let docs = ["README.md", "CHANGELOG.md", "docs/guide.md"];
    let (_tmp_plain, root_plain) = foreign_fixture(&[
        ("package.json", package),
        ("README.md", "// x\n"),
        ("CHANGELOG.md", "// x\n"),
        ("docs/guide.md", "// x\n"),
    ]);
    let (_tmp_installed, root_installed) = mocha_fixture(
        package,
        "12.0.3",
        &["README.md", "CHANGELOG.md", "docs/guide.md"],
    );
    let profile = node_script_profile();
    for (label, root) in [
        ("without install", root_plain.as_path()),
        ("with install", root_installed.as_path()),
    ] {
        for path in docs {
            let plan = deno_plan(root, deno_changes(&[path]), &profile, false);
            assert!(!plan.refused, "{label} {path}: {plan:?}");
            assert!(plan.steps.is_empty(), "{label} {path}: {plan:?}");
            assert_eq!(plan.fallback_reason, None, "{label} {path}: {plan:?}");
        }
    }

    let (_tmp_marker, root_marker) =
        mocha_fixture(package, "12.0.3", &["src/a.js", "test/a.test.js"]);
    std::fs::write(
        root_marker.join("pyproject.toml"),
        "[project]\nname = \"fx\"\n",
    )
    .expect("pyproject.toml");
    let detected = crate::platform::repository::detect_repository(root_marker.as_std_path());
    let refused = deno_plan(&root_marker, deno_changes(&["src/a.js"]), &detected, false);
    assert!(refused.refused, "{refused:?}");
    assert!(refused.steps.is_empty(), "{refused:?}");
    assert_eq!(
        refused.fallback_reason.as_deref(),
        Some(NO_PLANNER_REFUSED),
        "{refused:?}"
    );
    let allowed = deno_plan(&root_marker, deno_changes(&["src/a.js"]), &detected, true);
    assert!(!allowed.refused, "{allowed:?}");
    assert_eq!(
        allowed.fallback_reason.as_deref(),
        Some(NO_PLANNER_FULL),
        "{allowed:?}"
    );
}

// ---- 0702: Mocha planner tests ----

const MOCHA_PKG: &str = "{\"scripts\":{\"test\":\"mocha\"}}\n";

const MOCHA_NO_RUNNER: &str = "package.json has no `test` script, or it is the npm placeholder or anything other than exactly `node --test`, `vitest run`, `vitest`, `mocha` or `jest`, so fast scope cannot tell which test files cover a change";

const MOCHA_LIFECYCLE: &str = "package.json has a `pretest` or `posttest` script, which npm runs around `test` and a direct `node --test`, `vitest run`, `vitest`, `mocha` or `jest` run would skip";

const MOCHA_RM1: &str = "Mocha is not installed in node_modules at the repository root (node_modules/mocha/package.json must name mocha and give a version written MAJOR.MINOR.PATCH, and node_modules/mocha/bin/mocha.js must exist), so fast scope cannot start it (install the project's dependencies)";

const MOCHA_RM3: &str = "the installed Mocha (node_modules/mocha) resolves to a place outside the repository, which fast scope does not start";

const MOCHA_RM4B: &str = "fast scope stopped looking for Mocha settings after 64 parent folders, so it cannot tell which test files would run";

const MOCHA_RM7: &str =
    "fast scope plans Mocha only on Windows and Linux, the only hosts where it was observed";

const MOCHA_RM8: &str = "MOCHA_OPTIONS is set in the environment, which Mocha reads as extra options on top of the command line, so fast scope cannot tell what the run would do";

fn mocha_rm0(root: &Path, cwd: &Path) -> String {
    let root_text = dunce::canonicalize(root)
        .map(|path| path.display().to_string())
        .unwrap_or_else(|_| root.display().to_string());
    let cwd_text = if cwd.as_os_str().is_empty() {
        "<unknown folder>".to_string()
    } else {
        dunce::canonicalize(cwd)
            .map(|path| path.display().to_string())
            .unwrap_or_else(|_| cwd.display().to_string())
    };
    format!(
        "ledgerful verify is running from {cwd_text}, not from the repository root {root_text}; fast scope starts Mocha in the folder it was launched from, so it plans Mocha only when launched from the repository root (run it from {root_text})"
    )
}

fn mocha_rm2(version: &str) -> String {
    format!(
        "the installed Mocha is version {version}; fast scope plans Mocha 11.0.0 to 12.0.3 only (four releases were tried, and other releases have not been checked)"
    )
}

fn mocha_rm4(list: &str) -> String {
    format!(
        "the project has Mocha settings ({list}), which can add test files to, drop test files from or change the result of a run, so fast scope cannot tell which test files would run"
    )
}

fn mocha_rm4a(folder: &str) -> String {
    format!(
        "fast scope could not check {folder} for Mocha settings, so it cannot tell which test files would run"
    )
}

fn mocha_rm5(list: &str) -> String {
    format!(
        "changed file(s) in a folder named test that are not named like a Mocha test file (<name>.test.js, <name>.spec.js, <name>-test.js, <name>_test.js or test-<name>.js, or the same with .cjs or .mjs), so fast scope cannot tell a test from a helper or fixture: {list}"
    )
}

fn mocha_rm6(list: &str) -> String {
    format!(
        "no Mocha test file found for changed Node source file(s) (a test file is named <name>.test.js, <name>.spec.js, <name>-test.js, <name>_test.js or test-<name>.js, or the same with .cjs or .mjs, in the same folder or in the matching folder under test/): {list}"
    )
}

fn mocha_changed_description(n: usize) -> String {
    format!("Scoped: mocha on {n} changed test file(s)")
}

fn mocha_found_description(n: usize, k: usize) -> String {
    format!("Scoped: mocha on {n} file(s), {k} found by name for changed source file(s)")
}

fn mocha_steps(
    root: &camino::Utf8Path,
    changes: Vec<ChangedFile>,
    host: Host,
    cwd: &Path,
    options: Option<&std::ffi::OsStr>,
) -> Result<Vec<VerificationStep>, String> {
    let packet = ImpactPacket {
        changes,
        ..ImpactPacket::default()
    };
    plan_fast_steps_for_host(&packet, root.as_std_path(), host, cwd, options)
}

fn mocha_at_root(
    root: &camino::Utf8Path,
    changes: Vec<ChangedFile>,
) -> Result<Vec<VerificationStep>, String> {
    mocha_steps(root, changes, Host::Windows, root.as_std_path(), None)
}

fn mocha_command(files: &[&str]) -> String {
    format!(
        "node node_modules/mocha/bin/mocha.js --forbid-only --fail-zero --no-watch --no-dry-run --no-delay --no-invert --reporter=min {}",
        files.join(" ")
    )
}

fn assert_mocha_step(
    result: Result<Vec<VerificationStep>, String>,
    files: &[&str],
    description: &str,
    label: &str,
) {
    let steps = match result {
        Ok(steps) => steps,
        Err(error) => panic!("{label}: expected a Mocha plan, got refusal: {error}"),
    };
    assert_eq!(
        steps.len(),
        1,
        "{label}: expected exactly one step, got {steps:?}"
    );
    let step = &steps[0];
    assert_eq!(step.command, mocha_command(files), "{label}");
    assert_eq!(step.timeout_secs, 400, "{label}");
    assert!(!step.shell, "{label}");
    assert_eq!(step.budget_source.as_deref(), Some("auto"), "{label}");
    assert_eq!(step.description, description, "{label}");
}

fn assert_mocha_err(result: Result<Vec<VerificationStep>, String>, trigger: &str, label: &str) {
    let error = match result {
        Ok(steps) => panic!("{label}: expected a refusal, got plan: {steps:?}"),
        Err(error) => error,
    };
    assert_eq!(error, format!("{trigger}; {NODE_REMEDY}"), "{label}");
}

fn mocha_fixture_under(
    sub: &str,
    package: &str,
    version: &str,
    files: &[&str],
) -> (tempfile::TempDir, camino::Utf8PathBuf) {
    let mut entries: Vec<(String, String)> = vec![
        (format!("{sub}/package.json"), package.to_string()),
        (
            format!("{sub}/node_modules/mocha/package.json"),
            format!("{{\"name\":\"mocha\",\"version\":\"{version}\"}}\n"),
        ),
        (
            format!("{sub}/node_modules/mocha/bin/mocha.js"),
            "throw new Error(\"the real Mocha must not run\");\n".to_string(),
        ),
    ];
    entries.extend(
        files
            .iter()
            .map(|path| (format!("{sub}/{path}"), "// x\n".to_string())),
    );
    let pairs: Vec<(&str, &str)> = entries
        .iter()
        .map(|(path, body)| (path.as_str(), body.as_str()))
        .collect();
    let (tmp, _root) = foreign_fixture(&pairs);
    let root = camino::Utf8PathBuf::from_path_buf(tmp.path().join(sub)).expect("utf8 temp");
    (tmp, root)
}

fn mocha_settings_entry(folder: &Path, name: &str) -> String {
    let canonical = dunce::canonicalize(folder).expect("canonical settings folder");
    format!(
        "{}/{}",
        canonical.display().to_string().replace('\\', "/"),
        name
    )
}

#[test]
fn mocha_fast_command_and_recognition_table() {
    let plan_case = |label: &str,
                     package: &str,
                     fixture_files: &[&str],
                     changes: Vec<ChangedFile>,
                     expected_files: &[&str],
                     description: &str| {
        let (_tmp, root) = mocha_fixture(package, "12.0.3", fixture_files);
        for host in [Host::Windows, Host::Linux] {
            let result = mocha_steps(&root, changes.clone(), host, root.as_std_path(), None);
            assert_mocha_step(
                result,
                expected_files,
                description,
                &format!("{label} {host:?}"),
            );
        }
    };

    plan_case(
        "script mocha, changed test",
        MOCHA_PKG,
        &["src/a.js", "test/a.test.js"],
        vec![node_change("test/a.test.js")],
        &["test/a.test.js"],
        &mocha_changed_description(1),
    );
    plan_case(
        "script trimmed mocha, changed test",
        "{\"scripts\":{\"test\":\"  mocha  \"}}\n",
        &["src/a.js", "test/a.test.js"],
        vec![node_change("test/a.test.js")],
        &["test/a.test.js"],
        &mocha_changed_description(1),
    );
    plan_case(
        "extra unrelated scripts",
        "{\"scripts\":{\"test\":\"mocha\",\"lint\":\"eslint .\",\"build\":\"tsc\",\"start\":\"node index.js\"}}\n",
        &["src/a.js", "test/a.test.js"],
        vec![node_change("src/a.js")],
        &["test/a.test.js"],
        &mocha_found_description(1, 1),
    );
    {
        let (_tmp, root) = mocha_fixture(MOCHA_PKG, "12.0.3", &["src/a.js", "test/a.test.js"]);
        fs::create_dir_all(root.join("node_modules/vitest")).unwrap();
        fs::write(
            root.join("node_modules/vitest/package.json"),
            "{\"name\":\"vitest\",\"version\":\"5.1.2\"}\n",
        )
        .unwrap();
        fs::write(root.join("node_modules/vitest/vitest.mjs"), "// x\n").unwrap();
        for host in [Host::Windows, Host::Linux] {
            let result = mocha_steps(
                &root,
                vec![node_change("src/a.js")],
                host,
                root.as_std_path(),
                None,
            );
            assert_mocha_step(
                result,
                &["test/a.test.js"],
                &mocha_found_description(1, 1),
                &format!("second runner installed {host:?}"),
            );
        }
    }
    plan_case(
        "source with mirror test",
        MOCHA_PKG,
        &["src/a.js", "test/a.test.js"],
        vec![node_change("src/a.js")],
        &["test/a.test.js"],
        &mocha_found_description(1, 1),
    );
    plan_case(
        "source with sibling test",
        MOCHA_PKG,
        &["src/a.js", "src/a.test.js"],
        vec![node_change("src/a.js")],
        &["src/a.test.js"],
        &mocha_found_description(1, 1),
    );
    plan_case(
        "source plus changed mirror test counts as changed",
        MOCHA_PKG,
        &["src/a.js", "test/a.test.js"],
        vec![node_change("src/a.js"), node_change("test/a.test.js")],
        &["test/a.test.js"],
        &mocha_changed_description(1),
    );
    plan_case(
        "two sources and one changed test, sorted unique",
        MOCHA_PKG,
        &["src/a.js", "test/a.test.js", "src/b.js", "src/b.test.js"],
        vec![
            node_change("src/b.js"),
            node_change("src/a.js"),
            node_change("test/a.test.js"),
            node_change("src/a.js"),
        ],
        &["src/b.test.js", "test/a.test.js"],
        &mocha_found_description(2, 1),
    );

    let (_tmp, root) = mocha_fixture(MOCHA_PKG, "12.0.3", &["src/a.js", "test/a.test.js"]);
    let steps = match mocha_steps(
        &root,
        vec![node_change("src/a.js")],
        Host::Windows,
        root.as_std_path(),
        None,
    ) {
        Ok(steps) => steps,
        Err(error) => panic!("prepare_rule_step fixture: {error}"),
    };
    assert_eq!(steps.len(), 1, "{steps:?}");
    let prepared = crate::verify::runner::prepare_rule_step(
        &steps[0],
        false,
        &crate::platform::process_policy::ProcessPolicy::default(),
    )
    .expect("prepare_rule_step accepts the planned Mocha command");
    assert_eq!(
        prepared.execution_mode,
        crate::verify::runner::ExecutionMode::Direct
    );
    assert_eq!(prepared.executable, "node");
    assert_eq!(
        prepared.args,
        vec![
            "node_modules/mocha/bin/mocha.js".to_string(),
            "--forbid-only".to_string(),
            "--fail-zero".to_string(),
            "--no-watch".to_string(),
            "--no-dry-run".to_string(),
            "--no-delay".to_string(),
            "--no-invert".to_string(),
            "--reporter=min".to_string(),
            "test/a.test.js".to_string(),
        ]
    );
}

#[test]
fn mocha_fast_project_gate_table() {
    let files = ["src/a.js", "test/a.test.js"];
    {
        let (_tmp, root) = mocha_fixture(MOCHA_PKG, "12.0.3", &files);
        fs::remove_file(root.join("package.json")).unwrap();
        let result = mocha_at_root(&root, vec![node_change("src/a.js")]);
        assert_mocha_err(result, NODE_BAD_MANIFEST, "missing package.json");
    }
    {
        let (_tmp, root) = mocha_fixture("{\n", "12.0.3", &files);
        let result = mocha_at_root(&root, vec![node_change("src/a.js")]);
        assert_mocha_err(result, NODE_BAD_MANIFEST, "package.json is not JSON");
    }
    for (label, package) in [
        ("pretest", r#"{"scripts":{"test":"mocha","pretest":"x"}}"#),
        ("posttest", r#"{"scripts":{"test":"mocha","posttest":"x"}}"#),
        (
            "pretest empty",
            r#"{"scripts":{"test":"mocha","pretest":""}}"#,
        ),
        (
            "posttest empty",
            r#"{"scripts":{"test":"mocha","posttest":""}}"#,
        ),
    ] {
        let (_tmp, root) = mocha_fixture(package, "12.0.3", &files);
        let result = mocha_at_root(&root, vec![node_change("src/a.js")]);
        assert_mocha_err(result, MOCHA_LIFECYCLE, label);
    }
    {
        let package = r#"{"scripts":{"test":"mocha --recursive"}}"#;
        let (_tmp, root) = mocha_fixture(package, "12.0.3", &files);
        let result = mocha_at_root(&root, vec![node_change("src/a.js")]);
        assert_mocha_err(result, MOCHA_NO_RUNNER, "mocha --recursive");
    }
    {
        let (_tmp, root) = mocha_fixture(MOCHA_PKG, "12.0.3", &files);
        let nested = root.join("src");
        let result = mocha_steps(
            &root,
            vec![node_change("src/a.js")],
            Host::Windows,
            nested.as_std_path(),
            None,
        );
        assert_mocha_err(
            result,
            &mocha_rm0(root.as_std_path(), nested.as_std_path()),
            "nested cwd",
        );
    }
    {
        let (_tmp, root) = mocha_fixture(MOCHA_PKG, "12.0.3", &files);
        let empty = Path::new("");
        let result = mocha_steps(
            &root,
            vec![node_change("src/a.js")],
            Host::Windows,
            empty,
            None,
        );
        assert_mocha_err(result, &mocha_rm0(root.as_std_path(), empty), "empty cwd");
    }
    {
        let (_tmp, root) = mocha_fixture(MOCHA_PKG, "12.0.3", &files);
        let result = mocha_steps(
            &root,
            vec![node_change("src/a.js")],
            Host::Other,
            root.as_std_path(),
            None,
        );
        assert_mocha_err(result, MOCHA_RM7, "Host::Other");
    }
    {
        let (_tmp, root) = mocha_fixture(MOCHA_PKG, "12.0.3", &["src/a.js"]);
        let result = mocha_steps(
            &root,
            vec![node_change("src/a.js")],
            Host::Other,
            root.as_std_path(),
            None,
        );
        assert_mocha_err(
            result,
            &mocha_rm6("src/a.js"),
            "Host::Other with no matching test gives RM6",
        );
    }
    {
        let package = r#"{"scripts":{"test":"mocha","pretest":"x"}}"#;
        let (_tmp, root) = mocha_fixture(package, "12.0.3", &files);
        fs::remove_dir_all(root.join("node_modules")).unwrap();
        let result = mocha_at_root(&root, vec![node_change("src/a.js")]);
        assert_mocha_err(result, MOCHA_LIFECYCLE, "lifecycle beats missing install");
    }
    {
        let (_tmp, root) = mocha_fixture(MOCHA_PKG, "12.0.3", &files);
        fs::remove_dir_all(root.join("node_modules")).unwrap();
        let nested = root.join("src");
        let result = mocha_steps(
            &root,
            vec![node_change("src/a.js")],
            Host::Windows,
            nested.as_std_path(),
            None,
        );
        assert_mocha_err(
            result,
            &mocha_rm0(root.as_std_path(), nested.as_std_path()),
            "RM0 beats RM1",
        );
    }
    {
        let (_tmp, root) = vitest_fixture(VITEST_PKG_RUN, "5.1.2", &["src/a.js"]);
        let result = mocha_steps(
            &root,
            vec![node_change("src/a.js")],
            Host::Linux,
            root.as_std_path(),
            None,
        );
        let error = result.expect_err("Vitest on Linux must keep its host refusal");
        assert_eq!(error, vt7(), "Vitest on Linux");
    }
}

#[test]
fn mocha_fast_install_table() {
    let files = ["src/a.js", "test/a.test.js"];
    let found = mocha_found_description(1, 1);
    for version in ["11.0.0", "11.8.0", "12.0.0", "12.0.2", "12.0.3", "11.99.99"] {
        let (_tmp, root) = mocha_fixture(MOCHA_PKG, version, &files);
        let result = mocha_at_root(&root, vec![node_change("src/a.js")]);
        assert_mocha_step(result, &["test/a.test.js"], &found, version);
    }
    for version in ["10.99.99", "12.0.4", "12.1.0", "13.0.0", "1.0.0"] {
        let (_tmp, root) = mocha_fixture(MOCHA_PKG, version, &files);
        let result = mocha_at_root(&root, vec![node_change("src/a.js")]);
        assert_mocha_err(result, &mocha_rm2(version), version);
    }
    for version in [
        "11.0",
        "v11.0.0",
        "11.0.0-beta.1",
        "11.0.0+x",
        "011.0.0",
        " 11.0.0",
    ] {
        let (_tmp, root) = mocha_fixture(MOCHA_PKG, version, &files);
        let result = mocha_at_root(&root, vec![node_change("src/a.js")]);
        assert_mocha_err(result, MOCHA_RM1, version);
    }
    for (label, body) in [
        ("number version", "{\"name\":\"mocha\",\"version\":12}\n"),
        ("missing version", "{\"name\":\"mocha\"}\n"),
        (
            "name mocha-x",
            "{\"name\":\"mocha-x\",\"version\":\"12.0.3\"}\n",
        ),
    ] {
        let (_tmp, root) = mocha_fixture(MOCHA_PKG, "12.0.3", &files);
        fs::write(root.join("node_modules/mocha/package.json"), body).unwrap();
        let result = mocha_at_root(&root, vec![node_change("src/a.js")]);
        assert_mocha_err(result, MOCHA_RM1, label);
    }
    {
        let (_tmp, root) = mocha_fixture(MOCHA_PKG, "12.0.3", &files);
        fs::remove_file(root.join("node_modules/mocha/bin/mocha.js")).unwrap();
        let result = mocha_at_root(&root, vec![node_change("src/a.js")]);
        assert_mocha_err(result, MOCHA_RM1, "no bin/mocha.js");
    }
    {
        let (_tmp, root) = mocha_fixture(MOCHA_PKG, "12.0.3", &files);
        let entry = root.join("node_modules/mocha/bin/mocha.js");
        fs::remove_file(&entry).unwrap();
        fs::create_dir(&entry).unwrap();
        let result = mocha_at_root(&root, vec![node_change("src/a.js")]);
        assert_mocha_err(result, MOCHA_RM1, "bin/mocha.js is a folder");
    }
    {
        let (_tmp, root) = mocha_fixture(MOCHA_PKG, "12.0.3", &files);
        fs::remove_dir_all(root.join("node_modules/mocha")).unwrap();
        fs::create_dir_all(root.join("node_modules/.bin")).unwrap();
        fs::write(
            root.join("node_modules/.bin/mocha"),
            "#!/usr/bin/env node\n",
        )
        .unwrap();
        let result = mocha_at_root(&root, vec![node_change("src/a.js")]);
        assert_mocha_err(result, MOCHA_RM1, "only node_modules/.bin/mocha");
    }
    {
        let (_tmp, root) = mocha_fixture(MOCHA_PKG, "12.0.3", &files);
        fs::remove_dir_all(root.join("node_modules")).unwrap();
        let result = mocha_at_root(&root, vec![node_change("src/a.js")]);
        assert_mocha_err(result, MOCHA_RM1, "no node_modules");
    }
    let padded_install = |total: usize| {
        let prefix = "{\"name\":\"mocha\",\"version\":\"12.0.3\",\"pad\":\"";
        let suffix = "\"}\n";
        let body = format!(
            "{prefix}{}{suffix}",
            "a".repeat(total - prefix.len() - suffix.len())
        );
        assert_eq!(body.len(), total);
        body
    };
    {
        let (_tmp, root) = mocha_fixture(MOCHA_PKG, "12.0.3", &files);
        fs::write(
            root.join("node_modules/mocha/package.json"),
            padded_install(1_048_576),
        )
        .unwrap();
        let result = mocha_at_root(&root, vec![node_change("src/a.js")]);
        assert_mocha_step(result, &["test/a.test.js"], &found, "1 MiB package");
    }
    {
        let (_tmp, root) = mocha_fixture(MOCHA_PKG, "12.0.3", &files);
        fs::write(
            root.join("node_modules/mocha/package.json"),
            padded_install(1_048_577),
        )
        .unwrap();
        let result = mocha_at_root(&root, vec![node_change("src/a.js")]);
        assert_mocha_err(result, MOCHA_RM1, "1 MiB plus one byte package");
    }
}

#[test]
fn mocha_fast_settings_table() {
    const NAMES: [&str; 7] = [
        ".mocharc.js",
        ".mocharc.cjs",
        ".mocharc.mjs",
        ".mocharc.json",
        ".mocharc.jsonc",
        ".mocharc.yaml",
        ".mocharc.yml",
    ];
    let files = ["src/a.js", "test/a.test.js"];
    let found = mocha_found_description(1, 1);

    // RM4a (an unreadable ancestor folder) is left out: no portable fixture
    // exists here; a unit test of the scan helper covers it in the next step.
    assert_eq!(
        mocha_rm4a("<folder>"),
        "fast scope could not check <folder> for Mocha settings, so it cannot tell which test files would run"
    );

    for name in NAMES {
        let (_tmp, root) = mocha_fixture(MOCHA_PKG, "12.0.3", &files);
        fs::write(root.join(name), "x\n").unwrap();
        let result = mocha_at_root(&root, vec![node_change("src/a.js")]);
        assert_mocha_err(result, &mocha_rm4(name), name);
    }
    for name in NAMES {
        let (tmp, root) = mocha_fixture_under("real/repo", MOCHA_PKG, "12.0.3", &files);
        let parent = tmp.path().join("real");
        fs::write(parent.join(name), "x\n").unwrap();
        let expected = mocha_settings_entry(&parent, name);
        let result = mocha_at_root(&root, vec![node_change("src/a.js")]);
        assert_mocha_err(result, &mocha_rm4(&expected), name);
    }
    {
        let (_tmp, root) = mocha_fixture(MOCHA_PKG, "12.0.3", &files);
        fs::create_dir(root.join(".mocharc.json")).unwrap();
        let result = mocha_at_root(&root, vec![node_change("src/a.js")]);
        assert_mocha_err(
            result,
            &mocha_rm4(".mocharc.json"),
            "settings name is a folder",
        );
    }
    {
        let (tmp, root) = mocha_fixture_under("repo", MOCHA_PKG, "12.0.3", &files);
        fs::write(root.join(".mocharc.yml"), "x\n").unwrap();
        fs::write(root.join(".mocharc.js"), "x\n").unwrap();
        let parent = tmp.path();
        fs::write(parent.join(".mocharc.json"), "x\n").unwrap();
        fs::write(parent.join(".mocharc.cjs"), "x\n").unwrap();
        let expected = format!(
            "{}, {}, {}, {}",
            ".mocharc.js",
            ".mocharc.yml",
            mocha_settings_entry(parent, ".mocharc.cjs"),
            mocha_settings_entry(parent, ".mocharc.json")
        );
        let result = mocha_at_root(&root, vec![node_change("src/a.js")]);
        assert_mocha_err(
            result,
            &mocha_rm4(&expected),
            "root then ancestors in fixed order",
        );
    }
    for value in ["{}", "null"] {
        let package = format!("{{\"scripts\":{{\"test\":\"mocha\"}},\"mocha\":{value}}}\n");
        let (_tmp, root) = mocha_fixture(&package, "12.0.3", &files);
        let result = mocha_at_root(&root, vec![node_change("src/a.js")]);
        assert_mocha_err(result, &mocha_rm4("package.json (mocha key)"), value);
    }
    {
        let package = r#"{"scripts":{"test":"mocha"},"mocha":null}"#;
        let (_tmp, root) = mocha_fixture(package, "12.0.3", &files);
        fs::write(root.join(".mocharc.yml"), "x\n").unwrap();
        let result = mocha_at_root(&root, vec![node_change("src/a.js")]);
        assert_mocha_err(
            result,
            &mocha_rm4(".mocharc.yml, package.json (mocha key)"),
            "root file before package key",
        );
    }
    {
        let (tmp, root) = mocha_fixture_under("real/repo", MOCHA_PKG, "12.0.3", &files);
        fs::write(
            tmp.path().join("real/package.json"),
            "{\"name\":\"parent\",\"mocha\":{\"spec\":\"x\"}}\n",
        )
        .unwrap();
        fs::write(root.join("test/mocha.opts"), "--recursive\n").unwrap();
        fs::write(root.join(".mocharc"), "x\n").unwrap();
        let result = mocha_at_root(&root, vec![node_change("src/a.js")]);
        assert_mocha_step(
            result,
            &["test/a.test.js"],
            &found,
            "parent key, mocha.opts and bare .mocharc plan",
        );
    }
    for (label, options) in [
        ("no options", None),
        ("empty options", Some("")),
        ("blank options", Some("  \t\n ")),
    ] {
        let (_tmp, root) = mocha_fixture(MOCHA_PKG, "12.0.3", &files);
        let options = options.map(std::ffi::OsStr::new);
        let result = mocha_steps(
            &root,
            vec![node_change("src/a.js")],
            Host::Windows,
            root.as_std_path(),
            options,
        );
        assert_mocha_step(result, &["test/a.test.js"], &found, label);
    }
    {
        let (_tmp, root) = mocha_fixture(MOCHA_PKG, "12.0.3", &files);
        let result = mocha_steps(
            &root,
            vec![node_change("src/a.js")],
            Host::Windows,
            root.as_std_path(),
            Some(std::ffi::OsStr::new("--bail")),
        );
        assert_mocha_err(result, MOCHA_RM8, "--bail");
    }
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        let (_tmp, root) = mocha_fixture(MOCHA_PKG, "12.0.3", &files);
        let result = mocha_steps(
            &root,
            vec![node_change("src/a.js")],
            Host::Windows,
            root.as_std_path(),
            Some(std::ffi::OsStr::from_bytes(b"--bail\xff")),
        );
        assert_mocha_err(result, MOCHA_RM8, "non-UTF-8 MOCHA_OPTIONS");
    }
    {
        let (_tmp, root) = mocha_fixture(MOCHA_PKG, "12.0.3", &files);
        fs::write(root.join(".mocharc.json"), "x\n").unwrap();
        let result = mocha_steps(
            &root,
            vec![node_change("src/a.js")],
            Host::Windows,
            root.as_std_path(),
            Some(std::ffi::OsStr::new("--bail")),
        );
        assert_mocha_err(result, &mocha_rm4(".mocharc.json"), "RM4 beats RM8");
    }
    {
        let tmp = tempfile::tempdir().expect("tempdir");
        let mut root_path = tmp.path().to_path_buf();
        for _ in 0..66 {
            root_path.push("a");
        }
        fs::create_dir_all(root_path.join("node_modules/mocha/bin")).unwrap();
        fs::write(root_path.join("package.json"), MOCHA_PKG).unwrap();
        fs::write(
            root_path.join("node_modules/mocha/package.json"),
            "{\"name\":\"mocha\",\"version\":\"12.0.3\"}\n",
        )
        .unwrap();
        fs::write(
            root_path.join("node_modules/mocha/bin/mocha.js"),
            "throw new Error(\"the real Mocha must not run\");\n",
        )
        .unwrap();
        fs::create_dir_all(root_path.join("src")).unwrap();
        fs::write(root_path.join("src/a.js"), "// x\n").unwrap();
        fs::create_dir_all(root_path.join("test")).unwrap();
        fs::write(root_path.join("test/a.test.js"), "// x\n").unwrap();
        let root = camino::Utf8PathBuf::from_path_buf(root_path).expect("utf8 depth root");
        let result = mocha_at_root(&root, vec![node_change("src/a.js")]);
        assert_mocha_err(result, MOCHA_RM4B, "settings depth limit");
    }
}

#[test]
fn mocha_fast_selection_table() {
    for ext in ["js", "cjs", "mjs"] {
        let names = [
            format!("a.test.{ext}"),
            format!("a.spec.{ext}"),
            format!("a-test.{ext}"),
            format!("a_test.{ext}"),
            format!("test-a.{ext}"),
        ];
        for name in names {
            let beside = format!("src/{name}");
            let (_tmp_b, root_b) =
                mocha_fixture(MOCHA_PKG, "12.0.3", &["src/a.js", beside.as_str()]);
            let result = mocha_at_root(&root_b, vec![node_change("src/a.js")]);
            assert_mocha_step(
                result,
                &[beside.as_str()],
                &mocha_found_description(1, 1),
                &format!("beside {beside}"),
            );
            let mirror = format!("test/{name}");
            let (_tmp_m, root_m) =
                mocha_fixture(MOCHA_PKG, "12.0.3", &["src/a.js", mirror.as_str()]);
            let result = mocha_at_root(&root_m, vec![node_change("src/a.js")]);
            assert_mocha_step(
                result,
                &[mirror.as_str()],
                &mocha_found_description(1, 1),
                &format!("mirror {mirror}"),
            );
        }
    }
    {
        let (_tmp, root) = mocha_fixture(MOCHA_PKG, "12.0.3", &["lib/b/c.js", "test/b/c.test.js"]);
        let result = mocha_at_root(&root, vec![node_change("lib/b/c.js")]);
        assert_mocha_step(
            result,
            &["test/b/c.test.js"],
            &mocha_found_description(1, 1),
            "lib prefix stripped",
        );
    }
    {
        let (_tmp, root) =
            mocha_fixture(MOCHA_PKG, "12.0.3", &["tools/x.js", "test/tools/x.test.js"]);
        let result = mocha_at_root(&root, vec![node_change("tools/x.js")]);
        assert_mocha_step(
            result,
            &["test/tools/x.test.js"],
            &mocha_found_description(1, 1),
            "no prefix mirrors under test/tools",
        );
    }
    {
        let (_tmp, root) = mocha_fixture(MOCHA_PKG, "12.0.3", &["x.js", "test/x.test.js"]);
        let result = mocha_at_root(&root, vec![node_change("x.js")]);
        assert_mocha_step(
            result,
            &["test/x.test.js"],
            &mocha_found_description(1, 1),
            "root source mirrors under test",
        );
    }
    {
        let (_tmp, root) = mocha_fixture(
            MOCHA_PKG,
            "12.0.3",
            &[
                "src/lib/a.js",
                "test/lib/a.test.js",
                "test/src/lib/a.test.js",
            ],
        );
        let result = mocha_at_root(&root, vec![node_change("src/lib/a.js")]);
        assert_mocha_step(
            result,
            &["test/lib/a.test.js"],
            &mocha_found_description(1, 1),
            "only one leading src or lib is stripped",
        );
    }
    {
        let (_tmp, root) = mocha_fixture(
            MOCHA_PKG,
            "12.0.3",
            &["src/a.js", "src/a.test.js", "test/a.test.js"],
        );
        let result = mocha_at_root(&root, vec![node_change("src/a.js")]);
        assert_mocha_step(
            result,
            &["src/a.test.js", "test/a.test.js"],
            &mocha_found_description(2, 2),
            "sibling and mirror both selected",
        );
    }
    for file in ["src/A.test.js", "test/A.test.js"] {
        let (_tmp, root) = mocha_fixture(MOCHA_PKG, "12.0.3", &["src/a.js", file]);
        let result = mocha_at_root(&root, vec![node_change("src/a.js")]);
        assert_mocha_err(
            result,
            &mocha_rm6("src/a.js"),
            &format!("case differs {file}"),
        );
    }
    // A folder is spelled exactly as well, also where the disk ignores case.
    for (source, file) in [
        ("src/a.js", "Test/a.test.js"),
        ("src/User/a.js", "test/user/a.test.js"),
    ] {
        for changed in [vec![source], vec![source, file]] {
            let (_tmp, root) = mocha_fixture(MOCHA_PKG, "12.0.3", &[source, file]);
            let changes = changed.iter().map(|path| node_change(path)).collect();
            assert_mocha_err(
                mocha_at_root(&root, changes),
                &mocha_rm6(source),
                &format!("folder case differs {changed:?}"),
            );
        }
    }
    {
        let (_tmp, root) = mocha_fixture(MOCHA_PKG, "12.0.3", &["src/a.js", "test/a.test.js"]);
        let renamed = py_change("src/a.js", "Renamed", Some("src/old.js"));
        assert_mocha_step(
            mocha_at_root(&root, vec![renamed]),
            &["test/a.test.js"],
            &mocha_found_description(1, 1),
            "a renamed source selects by its new name",
        );
    }
    {
        let (_tmp, root) = mocha_fixture(MOCHA_PKG, "12.0.3", &["test.js"]);
        let result = mocha_at_root(&root, vec![node_change("test.js")]);
        assert_mocha_step(
            result,
            &["test.js"],
            &mocha_changed_description(1),
            "changed test.js",
        );
    }
    {
        let (_tmp, root) = mocha_fixture(MOCHA_PKG, "12.0.3", &["src/a.test.js"]);
        let result = mocha_at_root(&root, vec![py_change("src/a.js", "Deleted", None)]);
        assert_mocha_step(
            result,
            &["src/a.test.js"],
            &mocha_found_description(1, 1),
            "deleted source selects sibling test",
        );
    }
    {
        let (_tmp, root) = mocha_fixture(MOCHA_PKG, "12.0.3", &[]);
        let result = mocha_at_root(&root, vec![py_change("src/a.test.js", "Deleted", None)]);
        assert_mocha_err(result, NODE_NO_SOURCE, "deleted test alone");
    }
    {
        let (_tmp, root) = mocha_fixture(
            MOCHA_PKG,
            "12.0.3",
            &["src/a.js", "src/b.js", "src/b.test.js"],
        );
        let result = mocha_at_root(
            &root,
            vec![node_change("src/a.js"), node_change("src/b.js")],
        );
        assert_mocha_err(
            result,
            &mocha_rm6("src/a.js"),
            "source without match beside runnable test",
        );
    }
    for path in ["test/helper.js", "test/support/user.js"] {
        let (_tmp, root) = mocha_fixture(MOCHA_PKG, "12.0.3", &[path]);
        let result = mocha_at_root(&root, vec![node_change(path)]);
        assert_mocha_err(result, &mocha_rm5(path), path);
    }
    {
        let (_tmp, root) = mocha_fixture(
            MOCHA_PKG,
            "12.0.3",
            &["Test/helper.js", "Test/helper.test.js"],
        );
        let result = mocha_at_root(&root, vec![node_change("Test/helper.js")]);
        assert_mocha_step(
            result,
            &["Test/helper.test.js"],
            &mocha_found_description(1, 1),
            "Test/helper.js is an ordinary source",
        );
    }
    {
        let (_tmp, root) = mocha_fixture(MOCHA_PKG, "12.0.3", &["src/a.js"]);
        fs::create_dir_all(root.join("src/a.test.js")).unwrap();
        let result = mocha_at_root(&root, vec![node_change("src/a.js")]);
        assert_mocha_err(
            result,
            &mocha_rm6("src/a.js"),
            "directory named a.test.js is not a match",
        );
    }
}

#[test]
fn mocha_fast_shared_refusals_table() {
    let files = ["src/a.js", "test/a.test.js"];
    let control = |list: &str| format!("changed path(s) contain control characters: {list}");
    {
        let (_tmp, root) = mocha_fixture(MOCHA_PKG, "12.0.3", &files);
        let result = mocha_at_root(&root, vec![node_change("src/a\u{1}b.js")]);
        assert_mocha_err(
            result,
            &control("src/a\\u{1}b.js"),
            "control character in path",
        );
    }
    {
        let (_tmp, root) = mocha_fixture(MOCHA_PKG, "12.0.3", &files);
        let result = mocha_at_root(
            &root,
            vec![py_change("src/b.js", "Renamed", Some("src/old\u{1}.js"))],
        );
        assert_mocha_err(
            result,
            &control("src/old\\u{1}.js"),
            "control character in old path",
        );
    }
    {
        let (_tmp, root) = mocha_fixture(
            MOCHA_PKG,
            "12.0.3",
            &["package-lock.json", "src/a.js", "test/a.test.js"],
        );
        let result = mocha_at_root(
            &root,
            vec![
                node_change("package.json"),
                node_change("package-lock.json"),
            ],
        );
        assert_mocha_err(
            result,
            &node_manifest("package-lock.json, package.json"),
            "package.json and package-lock.json",
        );
    }
    for path in [".nvmrc", "src/a.ts", "src/a.jsx", "data.json"] {
        let (_tmp, root) = mocha_fixture(MOCHA_PKG, "12.0.3", &[path]);
        let result = mocha_at_root(&root, vec![node_change(path)]);
        assert_mocha_err(result, &node_unowned(path), path);
    }
    {
        let (_tmp, root) = mocha_fixture(MOCHA_PKG, "12.0.3", &[".nvmrc", "src/a.js"]);
        let result = mocha_at_root(
            &root,
            vec![node_change("package.json"), node_change(".nvmrc")],
        );
        assert_mocha_err(result, &node_unowned(".nvmrc"), "unowned beats manifest");
    }
    for path in ["src/we ird.js", "src/-a.js"] {
        let (_tmp, root) = mocha_fixture(MOCHA_PKG, "12.0.3", &[path]);
        let result = mocha_at_root(&root, vec![node_change(path)]);
        assert_mocha_err(result, &node_special(path), path);
    }
    {
        let (_tmp, root) = mocha_fixture(MOCHA_PKG, "12.0.3", &["pkg/a.js", "pkg/package.json"]);
        let result = mocha_at_root(&root, vec![node_change("pkg/a.js")]);
        assert_mocha_err(
            result,
            &format!("{NODE_NESTED}: pkg/a.js"),
            "nested package",
        );
    }
    {
        let (_tmp, root) = mocha_fixture(MOCHA_PKG, "12.0.3", &files);
        let result = mocha_at_root(&root, vec![node_change("src/gone/a.js")]);
        assert_mocha_err(
            result,
            &node_missing_folder("./src/gone"),
            "missing source folder",
        );
    }
    #[cfg(unix)]
    {
        let path = "src/a\\b.js";
        let (_tmp, root) = mocha_fixture(MOCHA_PKG, "12.0.3", &[path]);
        let result = mocha_at_root(&root, vec![node_change(path)]);
        assert_mocha_err(
            result,
            &node_special(path),
            "literal Unix backslash in file name",
        );
    }
    let names_for = |extra: usize| -> Vec<String> {
        (0..300)
            .map(|index| {
                if index == 0 {
                    format!("specs/t0000{}.test.js", "x".repeat(extra))
                } else {
                    format!("specs/t{index:04}.test.js")
                }
            })
            .collect()
    };
    {
        let names = names_for(1);
        let refs: Vec<&str> = names.iter().map(String::as_str).collect();
        let joined = refs.join(" ");
        assert_eq!(joined.len(), 6000);
        let (_tmp, root) = mocha_fixture(MOCHA_PKG, "12.0.3", &refs);
        let changes: Vec<ChangedFile> = refs.iter().map(|path| node_change(path)).collect();
        let result = mocha_at_root(&root, changes);
        assert_mocha_step(
            result,
            &refs,
            &mocha_changed_description(300),
            "6000 joined bytes plan",
        );
    }
    {
        let names = names_for(2);
        let refs: Vec<&str> = names.iter().map(String::as_str).collect();
        let joined = refs.join(" ");
        assert_eq!(joined.len(), 6001);
        let (_tmp, root) = mocha_fixture(MOCHA_PKG, "12.0.3", &refs);
        let changes: Vec<ChangedFile> = refs.iter().map(|path| node_change(path)).collect();
        let result = mocha_at_root(&root, changes);
        assert_mocha_err(
            result,
            "too many test files to pass on one command line (300 files, 6001 bytes of arguments, limit 6000)",
            "6001 joined bytes refused",
        );
    }
}

#[cfg(unix)]
#[test]
fn mocha_fast_unix_links_and_real_ancestors() {
    use std::os::unix::fs::symlink;
    let files = ["src/a.js", "test/a.test.js"];
    let found = mocha_found_description(1, 1);
    {
        let (_tmp, root) = mocha_fixture_under("repo", MOCHA_PKG, "12.0.3", &files);
        let store = root.join("node_modules/.pnpm/mocha@12.0.3/node_modules/mocha");
        fs::create_dir_all(store.parent().unwrap()).unwrap();
        fs::rename(root.join("node_modules/mocha"), &store).unwrap();
        symlink(
            ".pnpm/mocha@12.0.3/node_modules/mocha",
            root.join("node_modules/mocha"),
        )
        .unwrap();
        let result = mocha_at_root(&root, vec![node_change("src/a.js")]);
        assert_mocha_step(result, &["test/a.test.js"], &found, "internal symlink");
    }
    {
        let (_tmp, root) = mocha_fixture_under("repo", MOCHA_PKG, "12.0.3", &files);
        let link = root.join("node_modules/mocha");
        fs::remove_dir_all(&link).unwrap();
        symlink("mocha-gone", &link).unwrap();
        let result = mocha_at_root(&root, vec![node_change("src/a.js")]);
        assert_mocha_err(result, MOCHA_RM1, "dangling symlink");
    }
    {
        let outside = tempfile::tempdir().unwrap();
        let outside_install = outside.path().join("mocha");
        fs::create_dir_all(outside_install.join("bin")).unwrap();
        fs::write(
            outside_install.join("package.json"),
            "{\"name\":\"mocha\",\"version\":\"12.0.3\"}\n",
        )
        .unwrap();
        fs::write(outside_install.join("bin/mocha.js"), "// x\n").unwrap();
        let (_tmp, root) = mocha_fixture_under("repo", MOCHA_PKG, "12.0.3", &files);
        let link = root.join("node_modules/mocha");
        fs::remove_dir_all(&link).unwrap();
        symlink(&outside_install, &link).unwrap();
        let result = mocha_at_root(&root, vec![node_change("src/a.js")]);
        assert_mocha_err(result, MOCHA_RM3, "outside symlink");
    }
    {
        let (_tmp, root) = mocha_fixture_under("repo", MOCHA_PKG, "12.0.3", &files);
        let sibling_install = root
            .as_std_path()
            .parent()
            .unwrap()
            .join("repo-x")
            .join("mocha");
        fs::create_dir_all(sibling_install.join("bin")).unwrap();
        fs::write(
            sibling_install.join("package.json"),
            "{\"name\":\"mocha\",\"version\":\"12.0.3\"}\n",
        )
        .unwrap();
        fs::write(sibling_install.join("bin/mocha.js"), "// x\n").unwrap();
        let link = root.join("node_modules/mocha");
        fs::remove_dir_all(&link).unwrap();
        symlink(&sibling_install, &link).unwrap();
        let result = mocha_at_root(&root, vec![node_change("src/a.js")]);
        assert_mocha_err(result, MOCHA_RM3, "prefix sibling symlink");
    }
    {
        let (tmp, root) = mocha_fixture_under("real/repo", MOCHA_PKG, "12.0.3", &files);
        let real_parent = tmp.path().join("real");
        fs::write(real_parent.join(".mocharc.json"), "x\n").unwrap();
        let alias = camino::Utf8PathBuf::from_path_buf(tmp.path().join("alias")).unwrap();
        symlink(root.as_std_path(), alias.as_std_path()).unwrap();
        let result = mocha_steps(
            &alias,
            vec![node_change("src/a.js")],
            Host::Linux,
            alias.as_std_path(),
            None,
        );
        assert_mocha_err(
            result,
            &mocha_rm4(&mocha_settings_entry(&real_parent, ".mocharc.json")),
            "real ancestor settings through alias",
        );
    }
}

#[cfg(unix)]
#[test]
fn mocha_fast_refuses_a_mirror_folder_it_cannot_list() {
    use std::os::unix::fs::PermissionsExt;
    let files = ["src/a.js", "src/a.test.js", "test/a.test.js"];
    let (_tmp, root) = mocha_fixture(MOCHA_PKG, "12.0.3", &files);
    let mirror = root.join("test");
    let set = |mode| fs::set_permissions(&mirror, fs::Permissions::from_mode(mode)).unwrap();
    for mode in [0o111, 0o000] {
        set(mode);
        let locked = fs::read_dir(&mirror).is_err();
        let result = mocha_at_root(&root, vec![node_change("src/a.js")]);
        set(0o755);
        // The superuser can list it anyway.
        if locked {
            assert_mocha_err(
                result,
                "matching test folder(s) that could not be listed: ./test",
                &format!("unreadable mirror, mode {mode:o}"),
            );
        }
    }
}

#[test]
fn mocha_fast_does_not_look_in_tests_or_dunder_tests() {
    for test in ["tests/a.test.js", "src/__tests__/a.test.js"] {
        let (_tmp, root) = mocha_fixture(MOCHA_PKG, "12.0.3", &["src/a.js", test]);
        assert_mocha_err(
            mocha_at_root(&root, vec![node_change("src/a.js")]),
            &mocha_rm6("src/a.js"),
            test,
        );
    }
}

#[cfg(unix)]
#[test]
fn mocha_fast_ignores_a_tests_folder_it_cannot_list() {
    use std::os::unix::fs::PermissionsExt;
    let files = ["src/a.js", "test/a.test.js", "tests/a.test.js"];
    let (_tmp, root) = mocha_fixture(MOCHA_PKG, "12.0.3", &files);
    let other = root.join("tests");
    let set = |mode| fs::set_permissions(&other, fs::Permissions::from_mode(mode)).unwrap();
    set(0o000);
    let result = mocha_at_root(&root, vec![node_change("src/a.js")]);
    set(0o755);
    assert_mocha_step(
        result,
        &["test/a.test.js"],
        &mocha_found_description(1, 1),
        "unreadable tests folder",
    );
}

/// After a rename that only changes letter case, Git reports the old spelling.
#[cfg(windows)]
#[test]
fn mocha_fast_selects_a_file_with_an_old_spelling_once() {
    for changed in ["test/A.test.js", "Test/a.test.js"] {
        let (_tmp, root) = mocha_fixture(MOCHA_PKG, "12.0.3", &["src/a.js", "test/a.test.js"]);
        assert_mocha_step(
            mocha_at_root(&root, vec![node_change("src/a.js"), node_change(changed)]),
            &["test/a.test.js"],
            &mocha_changed_description(1),
            changed,
        );
    }
}

/// The same for a changed source: its folder decides where tests are looked up.
#[cfg(windows)]
#[test]
fn mocha_fast_finds_the_tests_of_a_source_with_an_old_spelling() {
    let beside = ["src/a.js", "src/a.test.js"];
    let mirrored = ["src/a.js", "test/a.test.js"];
    let found = mocha_found_description(1, 1);
    let changed = mocha_changed_description(1);
    for (files, changes, selected, description) in [
        (
            beside,
            vec!["Src/a.js", "Src/a.test.js"],
            "src/a.test.js",
            &changed,
        ),
        (beside, vec!["Src/A.js"], "src/a.test.js", &found),
        (mirrored, vec!["Src/a.js"], "test/a.test.js", &found),
        // Deleted sources: only the folder is still on disk.
        (
            ["src/b.js", "src/a.test.js"],
            vec!["Src/a.js"],
            "src/a.test.js",
            &found,
        ),
        (
            ["src/b.js", "test/a.test.js"],
            vec!["Src/a.js"],
            "test/a.test.js",
            &found,
        ),
    ] {
        let (_tmp, root) = mocha_fixture(MOCHA_PKG, "12.0.3", &files);
        let label = format!("{files:?} {changes:?}");
        let changes = changes.into_iter().map(node_change).collect();
        assert_mocha_step(
            mocha_at_root(&root, changes),
            &[selected],
            description,
            &label,
        );
    }
    let (_tmp, root) = mocha_fixture(MOCHA_PKG, "12.0.3", &["test/helper.js", "test/a.test.js"]);
    assert_mocha_err(
        mocha_at_root(&root, vec![node_change("Test/helper.js")]),
        &mocha_rm5("test/helper.js"),
        "a helper under the old spelling of test",
    );
}

/// The extension belongs to the name on disk too, in both directions.
#[cfg(windows)]
#[test]
fn mocha_fast_reads_the_extension_as_spelled_on_disk() {
    let found = mocha_found_description(1, 1);
    let direct = mocha_changed_description(1);
    for (extension, old) in [("js", "JS"), ("cjs", "Cjs"), ("mjs", "MJS")] {
        let source = format!("src/a.{extension}");
        let test = format!("test/a.test.{extension}");
        for (changed, description) in [
            (format!("src/a.{old}"), &found),
            (format!("test/a.test.{old}"), &direct),
        ] {
            let (_tmp, root) = mocha_fixture(MOCHA_PKG, "12.0.3", &[&source, &test]);
            assert_mocha_step(
                mocha_at_root(&root, vec![node_change(&changed)]),
                &[&test],
                description,
                &changed,
            );
        }
        let upper = format!("src/a.{old}");
        let (_tmp, root) = mocha_fixture(MOCHA_PKG, "12.0.3", &[&upper, &test]);
        let error = mocha_at_root(&root, vec![node_change(&source)]).expect_err("not covered");
        assert!(
            error.starts_with("changed path(s) outside what fast scope covers")
                && error.contains(&upper),
            "{error}"
        );
    }
}

/// Where letter case counts, the old spelling is a deleted file.
#[cfg(target_os = "linux")]
#[test]
fn mocha_fast_keeps_files_that_differ_in_case_apart() {
    let files = ["src/a.js", "test/a.test.js", "test/A.test.js"];
    let (_tmp, root) = mocha_fixture(MOCHA_PKG, "12.0.3", &files);
    assert_mocha_step(
        mocha_at_root(
            &root,
            vec![node_change("src/a.js"), node_change("test/A.test.js")],
        ),
        &["test/A.test.js", "test/a.test.js"],
        &mocha_found_description(2, 1),
        "two files",
    );
}

#[cfg(windows)]
#[test]
fn mocha_fast_windows_link_containment() {
    let make_junction = |link: &Path, target: &Path| {
        let output = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(mklink_path(link))
            .arg(mklink_path(target))
            .output()
            .expect("run mklink");
        assert!(
            output.status.success(),
            "mklink /J {} {} failed: {}",
            link.display(),
            target.display(),
            String::from_utf8_lossy(&output.stderr)
        );
    };
    let files = ["src/a.js", "test/a.test.js"];
    let found = mocha_found_description(1, 1);
    {
        let (_tmp, root) = mocha_fixture_under("repo", MOCHA_PKG, "12.0.3", &files);
        let store = root.join(".store/mocha");
        fs::create_dir_all(store.parent().unwrap()).unwrap();
        fs::rename(root.join("node_modules/mocha"), &store).unwrap();
        let link = root.join("node_modules/mocha");
        make_junction(link.as_std_path(), store.as_std_path());
        let result = mocha_at_root(&root, vec![node_change("src/a.js")]);
        fs::remove_dir(&link).unwrap();
        assert_mocha_step(result, &["test/a.test.js"], &found, "internal junction");
    }
    {
        let (_tmp, root) = mocha_fixture_under("repo", MOCHA_PKG, "12.0.3", &files);
        let target = root.join("gone-target");
        fs::create_dir_all(&target).unwrap();
        let link = root.join("node_modules/mocha");
        fs::remove_dir_all(&link).unwrap();
        make_junction(link.as_std_path(), target.as_std_path());
        fs::remove_dir(&target).unwrap();
        let result = mocha_at_root(&root, vec![node_change("src/a.js")]);
        fs::remove_dir(&link).unwrap();
        assert_mocha_err(result, MOCHA_RM1, "dangling junction");
    }
    {
        let outside = tempfile::tempdir().unwrap();
        let outside_install = outside.path().join("mocha");
        fs::create_dir_all(outside_install.join("bin")).unwrap();
        fs::write(
            outside_install.join("package.json"),
            "{\"name\":\"mocha\",\"version\":\"12.0.3\"}\n",
        )
        .unwrap();
        fs::write(outside_install.join("bin/mocha.js"), "// x\n").unwrap();
        let (_tmp, root) = mocha_fixture_under("repo", MOCHA_PKG, "12.0.3", &files);
        let link = root.join("node_modules/mocha");
        fs::remove_dir_all(&link).unwrap();
        make_junction(link.as_std_path(), &outside_install);
        let result = mocha_at_root(&root, vec![node_change("src/a.js")]);
        fs::remove_dir(&link).unwrap();
        assert_mocha_err(result, MOCHA_RM3, "outside junction");
    }
    {
        let (_tmp, root) = mocha_fixture_under("repo", MOCHA_PKG, "12.0.3", &files);
        let sibling_install = root
            .as_std_path()
            .parent()
            .unwrap()
            .join("repo-x")
            .join("mocha");
        fs::create_dir_all(sibling_install.join("bin")).unwrap();
        fs::write(
            sibling_install.join("package.json"),
            "{\"name\":\"mocha\",\"version\":\"12.0.3\"}\n",
        )
        .unwrap();
        fs::write(sibling_install.join("bin/mocha.js"), "// x\n").unwrap();
        let link = root.join("node_modules/mocha");
        fs::remove_dir_all(&link).unwrap();
        make_junction(link.as_std_path(), &sibling_install);
        let result = mocha_at_root(&root, vec![node_change("src/a.js")]);
        fs::remove_dir(&link).unwrap();
        assert_mocha_err(result, MOCHA_RM3, "prefix sibling junction");
    }
    {
        // The settings stand only above the junction, not above the real folder.
        let (tmp, root) = mocha_fixture_under("real/repo", MOCHA_PKG, "12.0.3", &files);
        let outer = tmp.path().join("outer");
        fs::create_dir_all(&outer).unwrap();
        fs::write(outer.join(".mocharc.json"), "{}\n").unwrap();
        let alias = outer.join("alias");
        make_junction(&alias, root.as_std_path());
        let result = mocha_steps(
            &root,
            vec![node_change("src/a.js")],
            Host::Windows,
            &alias,
            None,
        );
        fs::remove_dir(&alias).unwrap();
        let shown = dunce::canonicalize(&outer).unwrap();
        let shown = shown.display().to_string().replace('\\', "/");
        assert_mocha_err(
            result,
            &mocha_rm4(&format!("{shown}/.mocharc.json")),
            "settings above the junction",
        );
    }
    {
        let (_tmp, root) = mocha_fixture_under("repo", MOCHA_PKG, "12.0.3", &files);
        let flipped: String = root
            .as_str()
            .chars()
            .map(|ch| {
                if ch.is_ascii_uppercase() {
                    ch.to_ascii_lowercase()
                } else if ch.is_ascii_lowercase() {
                    ch.to_ascii_uppercase()
                } else {
                    ch
                }
            })
            .collect();
        let flipped_root = camino::Utf8PathBuf::from(flipped);
        let result = mocha_steps(
            &flipped_root,
            vec![node_change("src/a.js")],
            Host::Windows,
            root.as_std_path(),
            None,
        );
        assert_mocha_step(result, &["test/a.test.js"], &found, "case-variant root");
    }
    {
        let (_tmp, root) = mocha_fixture_under("repo", MOCHA_PKG, "12.0.3", &files);
        let verbatim = camino::Utf8PathBuf::from(format!("\\\\?\\{}", root.as_str()));
        let result = mocha_steps(
            &verbatim,
            vec![node_change("src/a.js")],
            Host::Windows,
            root.as_std_path(),
            None,
        );
        assert_mocha_step(result, &["test/a.test.js"], &found, "verbatim root");
    }
}

/// 0840: a changed `.gitignore` changes neither the test files nor the command.
#[test]
fn mocha_fast_git_ignore_beside_a_source_changes_nothing() {
    let files = ["src/a.js", "test/a.test.js", ".gitignore"];
    let (_tmp, root) = mocha_fixture(MOCHA_PKG, "12.0.3", &files);
    let source = mocha_at_root(&root, vec![node_change("src/a.js")]).expect("source alone");
    let both = mocha_at_root(
        &root,
        vec![node_change("src/a.js"), node_change(".gitignore")],
    );
    assert_eq!(both, Ok(source));
}
