//! 0722: a saved verification says what it covered.

use std::fs;
use std::path::Path;
use std::process::Command;

use serde_json::{Value, json};
use tempfile::tempdir;

use crate::cli_verify_assurance::write_tool_shim;
use crate::common::{git_add_and_commit, git_cmd, setup_git_repo};

/// Run the program with the cargo stand-in first on PATH and expect success.
fn run_ok(root: &Path, shim: &Path, args: &[&str]) -> String {
    let inherited = std::env::var("PATH").unwrap_or_default();
    let sep = if cfg!(windows) { ";" } else { ":" };
    let out = Command::new(env!("CARGO_BIN_EXE_ledgerful"))
        .args(args)
        .current_dir(root)
        .env("LEDGERFUL_NON_INTERACTIVE", "1")
        .env_remove("LEDGERFUL_STATE_DIR")
        .env("PATH", format!("{}{sep}{inherited}", shim.display()))
        .output()
        .expect("spawn ledgerful");
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(
        out.status.success(),
        "{args:?}: stdout={stdout} stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    stdout
}

fn parse(text: &str) -> Value {
    serde_json::from_str(text.trim()).unwrap_or_else(|err| panic!("JSON: {err}; {text}"))
}

#[test]
#[allow(non_snake_case)]
fn cli_verify_coverage_is_saved_and_read_back__slow() {
    let repo = tempdir().unwrap();
    let root = repo.path();
    setup_git_repo(root);
    fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = \"coverage-fixture\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )
    .unwrap();
    fs::write(root.join(".gitignore"), ".ledgerful/\n").unwrap();
    fs::write(root.join("CHANGELOG.md"), "## Unreleased\n").unwrap();
    git_add_and_commit(root, "init");
    git_cmd(root, &["branch", "base"]);
    fs::write(root.join("CHANGELOG.md"), "## Unreleased\n\n- one\n").unwrap();
    git_add_and_commit(root, "change");

    let shim_dir = tempdir().unwrap();
    let shim = shim_dir.path();
    write_tool_shim(shim, "cargo", &shim.join("cargo-invocations.log"), 0);

    let base_args = ["verify", "--scope", "fast", "--base-ref", "base"];
    run_ok(root, shim, &["verify", "--scope", "fast"]);
    run_ok(root, shim, &base_args);
    run_ok(root, shim, &["verify", "--scope", "full"]);
    run_ok(root, shim, &["verify", "git --version"]);

    let history: Value =
        parse(&fs::read_to_string(root.join(".ledgerful/reports/verify-history.json")).unwrap());
    let base_commit = history[1]["coverage"]["baseCommit"]
        .as_str()
        .expect("base commit")
        .to_string();
    assert_eq!(base_commit.len(), 40, "{history}");
    let fast = json!({"scope":"fast"});
    let since_base = json!({"scope":"fast","baseRef":"base","baseCommit":base_commit});
    let full = json!({"scope":"full"});
    let command = json!({"scope":"command"});
    for (row, expected) in [&fast, &since_base, &full, &command].iter().enumerate() {
        assert_eq!(&history[row]["coverage"], *expected, "{history}");
    }
    let latest =
        parse(&fs::read_to_string(root.join(".ledgerful/reports/latest-verify.json")).unwrap());
    assert_eq!(latest["coverage"], command, "{latest}");

    // The database keeps it in the stored plan; a run of a given command has no plan.
    let db = rusqlite::Connection::open(root.join(".ledgerful/state/ledger.db")).unwrap();
    let plans: Vec<Option<String>> = db
        .prepare("SELECT plan_json FROM verification_runs ORDER BY id ASC")
        .unwrap()
        .query_map([], |row| row.get::<_, Option<String>>(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    let stored: Vec<Option<Value>> = plans
        .iter()
        .map(|plan| plan.as_deref().map(|text| parse(text)["coverage"].clone()))
        .collect();
    assert_eq!(
        stored,
        [
            Some(fast.clone()),
            Some(since_base.clone()),
            Some(full.clone()),
            None
        ]
    );
    drop(db);

    // Newest first.
    let expected = [&command, &full, &since_base, &fast];
    let review = parse(&run_ok(root, shim, &["review", "HEAD~1..HEAD", "--json"]));
    let items = review["ciEvidence"]["items"].as_array().expect("items");
    let listed: Vec<&Value> = items.iter().map(|item| &item["coverage"]).collect();
    assert_eq!(listed, expected, "{review}");

    let audit = parse(&run_ok(
        root,
        shim,
        &["ledger", "audit", "--limit", "10", "--json"],
    ));
    assert_eq!(audit["ciTrend"], json!([true, true, true, true]), "{audit}");
    assert_eq!(
        audit["ciTrendCoverage"],
        json!([command, full, since_base, fast]),
        "{audit}"
    );

    let since = format!("quick check since base ({})", &base_commit[..7]);
    let review_text = run_ok(root, shim, &["review", "HEAD~1..HEAD"]);
    let audit_text = run_ok(root, shim, &["ledger", "audit", "--limit", "10"]);
    for text in [&review_text, &audit_text] {
        for label in ["own command", "full run", since.as_str(), "quick check"] {
            assert!(text.contains(label), "{label}: {text}");
        }
    }
}
