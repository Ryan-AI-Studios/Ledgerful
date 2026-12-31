use super::*;
use crate::config::model::Config;
use crate::impact::analysis::manifests::ManifestImpactProvider;
use crate::impact::analysis::{ImpactProvider, analyze_risk};
use crate::impact::packet::{FileBasis, RiskImpact, RiskLevel, SymbolComparison};
use crate::policy::rules::Rules;
use std::fs;
use std::path::PathBuf;
use tempfile::tempdir;

/// One changed file: `previous` is what it was, `current` what the disk holds.
struct File<'a> {
    path: &'a str,
    status: &'a str,
    previous: PreviousContent,
    current: Option<&'a str>,
}

fn modified<'a>(path: &'a str, previous: &str, current: &'a str) -> File<'a> {
    File {
        path,
        status: "Modified",
        previous: PreviousContent::Text(previous.to_string()),
        current: Some(current),
    }
}

/// A packet with `files`, compared. The previous versions are given, so no Git
/// repository is needed.
fn packet_of(files: &[File], mode: &str) -> ImpactPacket {
    let dir = tempdir().unwrap();
    let mut packet = ImpactPacket {
        analysis_mode: mode.to_string(),
        ..ImpactPacket::default()
    };
    let mut basis = BTreeMap::new();
    for file in files {
        if let Some(current) = file.current {
            let on_disk = dir.path().join(file.path);
            fs::create_dir_all(on_disk.parent().unwrap()).unwrap();
            fs::write(on_disk, current).unwrap();
        }
        packet.changes.push(ChangedFile {
            path: PathBuf::from(file.path),
            status: file.status.to_string(),
            ..ChangedFile::default()
        });
        basis.insert(
            PathBuf::from(file.path),
            FileBasis {
                previous: file.previous.clone(),
                other_on_disk: false,
                previous_symbols: None,
                comparison: SymbolComparison::default(),
            },
        );
    }
    packet.change_basis.files = Some(basis);
    load(dir.path(), &mut packet);
    packet
}

fn score(files: &[File]) -> RiskImpact {
    ManifestImpactProvider
        .analyze(
            &packet_of(files, "working_tree"),
            &Rules::default(),
            &Config::default(),
        )
        .unwrap()
}

fn cargo(previous: &str, current: &str) -> Vec<String> {
    score(&[modified("Cargo.toml", previous, current)]).texts()
}

fn npm(previous: &str, current: &str) -> Vec<String> {
    score(&[modified("package.json", previous, current)]).texts()
}

#[test]
fn cargo_sections_targets_and_workspace_are_compared() {
    let after = "[dependencies]\nserde = \"1\"\nlocal = { path = \"../local\" }\n\
                 [dev-dependencies]\ntempfile = \"3\"\n\
                 [build-dependencies]\ncc = { git = \"https://example.com/cc\" }\n\
                 [target.'cfg(unix)'.dependencies]\nlibc = \"0.2\"\n\
                 [workspace.dependencies]\nrand = \"0.9\"\n";
    assert_eq!(
        cargo("", after),
        [
            "Dependency added: libc 0.2",
            "Dependency added: local path ../local",
            "Dependency added: rand 0.9",
            "Dependency added: serde 1",
            "Build dependency added: cc git https://example.com/cc",
            "Development dependency added: tempfile 3",
        ]
    );
    assert_eq!(
        cargo(
            "[dependencies]\nserde = \"1\"\ngone = \"2\"\n",
            "[dependencies]\nserde = { workspace = true }\n"
        ),
        [
            "Dependency removed: gone",
            "Dependency changed: serde 1 → workspace",
        ]
    );
}

#[test]
fn cargo_settings_are_a_change() {
    let base = "[dependencies]\nserde = { version = \"1\", features = [\"derive\"] }\n";
    for edited in [
        base.replace("\"derive\"", "\"derive\", \"rc\""),
        base.replace("\"1\",", "\"1\", default-features = false,"),
        base.replace("\"1\",", "\"1\", optional = true,"),
        base.replace("\"1\",", "\"1\", package = \"other\","),
        base.replace("\"1\",", "\"1\", registry = \"mine\","),
    ] {
        assert_eq!(
            cargo(base, &edited),
            ["Dependency settings changed: serde"],
            "{edited}"
        );
    }
    assert_eq!(
        score(&[modified("Cargo.toml", base, "")]).level(),
        Some(RiskLevel::Medium)
    );
    let settings = base.replace("derive", "rc");
    assert_eq!(
        score(&[modified("Cargo.toml", base, &settings)]).level(),
        Some(RiskLevel::Low)
    );
}

#[test]
fn another_git_commit_tag_or_branch_is_shown() {
    let at = |reference: &str| {
        format!("[dependencies]\na = {{ git = \"https://example.com/a\", {reference} }}\n")
    };
    let old = at("rev = \"0123456789abcdef\"");
    let impact = score(&[modified("Cargo.toml", &old, &at("tag = \"v2\""))]);
    assert_eq!(
        impact.texts(),
        [
            "Dependency changed: a git https://example.com/a rev 0123456789ab → git https://example.com/a tag v2"
        ]
    );
    assert_eq!(impact.level(), Some(RiskLevel::Medium));
}

#[test]
fn npm_sections_are_normal_or_development() {
    let after = r#"{"dependencies":{"a":"1"},"optionalDependencies":{"b":"2"},
        "peerDependencies":{"c":"3"},"devDependencies":{"d":"4"}}"#;
    assert_eq!(
        npm("{}", after),
        [
            "Dependency added: a 1",
            "Dependency added: b 2",
            "Dependency added: c 3",
            "Development dependency added: d 4",
        ]
    );
    // A second section for a dependency that is already used is a setting.
    assert_eq!(
        npm(
            r#"{"dependencies":{"a":"1"}}"#,
            r#"{"dependencies":{"a":"1"},"peerDependencies":{"a":"1"}}"#
        ),
        ["Dependency settings changed: a"]
    );
}

#[test]
fn a_move_between_sections_is_one_change() {
    assert_eq!(
        cargo(
            "[dev-dependencies]\nserde = \"1\"\n",
            "[dependencies]\nserde = \"1\"\n"
        ),
        ["Dependency changed: serde: development → normal"]
    );
    assert_eq!(
        npm(
            r#"{"dependencies":{"a":"1"}}"#,
            r#"{"devDependencies":{"a":"1"}}"#
        ),
        ["Dependency changed: a: normal → development"]
    );
    // An entry beside an unchanged one is named for its own section.
    assert_eq!(
        cargo(
            "[dependencies]\ntokio = \"1\"\n",
            "[dependencies]\ntokio = \"1\"\n[dev-dependencies]\ntokio = \"1\"\n"
        ),
        ["Development dependency added: tokio 1"]
    );
}

#[test]
fn order_comments_and_spelling_are_no_change() {
    let before = "[dependencies]\na = \"1\"\nb = { version = \"2\", features = [\"x\", \"y\"] }\n";
    let after = "# why\n[dependencies]\n\
                 b = { features = [\"y\", \"x\"], version = \"2\", default-features = true, optional = false }\n\n\
                 [dependencies.a]\nversion   =   \"1\"\nfeatures = []\n";
    assert_eq!(cargo(before, after), Vec::<String>::new());
    assert_eq!(
        npm(
            r#"{"dependencies":{"a":"1","b":"2"}}"#,
            "{\n  \"dependencies\": { \"b\": \"2\", \"a\": \"1\" }\n}\n"
        ),
        Vec::<String>::new()
    );

    let mut packet = packet_of(&[modified("Cargo.toml", before, after)], "working_tree");
    analyze_risk(&mut packet, &Rules::default(), &Config::default()).unwrap();
    assert_eq!(packet.risk_reasons, ["Minimal changes detected"]);
}

#[test]
fn nothing_is_claimed_without_both_versions() {
    let added = "[dependencies]\nserde = \"1\"\n";
    let unknown = File {
        previous: PreviousContent::Unknown,
        ..modified("Cargo.toml", "", added)
    };
    assert_eq!(score(&[unknown]).texts(), Vec::<String>::new());
    assert_eq!(cargo("not toml [", added), Vec::<String>::new());
    assert_eq!(cargo(added, "not toml ["), Vec::<String>::new());
    assert_eq!(
        npm("{", r#"{"dependencies":{"a":"1"}}"#),
        Vec::<String>::new()
    );
}

#[test]
fn a_new_or_deleted_manifest_gets_one_reason() {
    let new = File {
        path: "crates/new/Cargo.toml",
        status: "Added",
        previous: PreviousContent::Absent,
        current: Some("[dependencies]\nserde = \"1\"\n"),
    };
    let gone = File {
        path: "web/package.json",
        status: "Deleted",
        previous: PreviousContent::Text(r#"{"dependencies":{"a":"1"}}"#.to_string()),
        current: None,
    };
    let impact = score(&[new, gone]);
    assert_eq!(
        impact.texts(),
        [
            "New package manifest: crates/new/Cargo.toml",
            "Package manifest deleted: web/package.json",
        ]
    );
    assert_eq!(impact.level(), Some(RiskLevel::Low));
}

#[test]
fn several_manifests_name_their_path() {
    let impact = score(&[
        modified("Cargo.toml", "", "[dependencies]\nserde = \"1\"\n"),
        modified("web/package.json", "{}", "{}"),
    ]);
    assert_eq!(impact.texts(), ["Dependency added: serde 1 (Cargo.toml)"]);
}

#[test]
fn a_runtime_dependency_is_medium_and_a_development_one_low() {
    let level = |current: &str| score(&[modified("Cargo.toml", "", current)]).level();
    let medium = Some(RiskLevel::Medium);
    assert_eq!(level("[dependencies]\na = \"1\"\n"), medium);
    assert_eq!(level("[build-dependencies]\na = \"1\"\n"), medium);
    assert_eq!(
        level("[dev-dependencies]\na = \"1\"\n"),
        Some(RiskLevel::Low)
    );
    // Many of one level do not add up to a higher one (0819).
    assert_eq!(
        level("[dependencies]\na = \"1\"\nb = \"1\"\nc = \"1\"\n"),
        medium
    );

    let mut packet = packet_of(
        &[modified(
            "Cargo.toml",
            "",
            "[dependencies]\nserde = \"1\"\n",
        )],
        "working_tree",
    );
    analyze_risk(&mut packet, &Rules::default(), &Config::default()).unwrap();
    assert_eq!(packet.risk_level, RiskLevel::Medium);
    assert_eq!(packet.risk_reasons, ["Dependency added: serde 1"]);
}

#[test]
fn ten_reasons_normal_ones_first() {
    let mut after = "[dev-dependencies]\naaa = \"1\"\n[dependencies]\n".to_string();
    for n in 10..21 {
        after.push_str(&format!("d{n} = \"1\"\n"));
    }
    let reasons = cargo("", &after);
    assert_eq!(reasons.len(), 11, "{reasons:?}");
    assert_eq!(reasons[0], "Dependency added: d10 1");
    assert_eq!(reasons[9], "Dependency added: d19 1");
    assert_eq!(reasons[10], ".. and 2 more dependency changes");
}

#[test]
fn url_credentials_are_not_shown() {
    let git = "[dependencies]\na = { git = \"https://me:secret@example.com/a\" }\n";
    assert_eq!(
        cargo("", git),
        ["Dependency added: a git https://example.com/a"]
    );
    // Only the credential differs: a change, with nothing of it shown.
    assert_eq!(
        cargo(git, &git.replace("secret", "other")),
        ["Dependency settings changed: a"]
    );
    assert_eq!(
        npm(
            r#"{"dependencies":{"a":"git+https://token@example.com/a#v1"}}"#,
            r#"{"dependencies":{"a":"git+https://token@example.com/a#v2"}}"#
        ),
        ["Dependency changed: a git+https://example.com/a#v1 → git+https://example.com/a#v2"]
    );
    assert_eq!(
        npm(
            "{}",
            r#"{"dependencies":{"a":"https://example.com/a.tgz?token=secret"}}"#
        ),
        ["Dependency added: a https://example.com/a.tgz?redacted"]
    );
}

#[test]
fn odd_urls_show_no_secret() {
    for hidden in [
        "https://u:se/cret@example.com/a",
        "https://u:se#cret@example.com/a",
        "https://u:se?cret@example.com/a",
        "https://u:12/secret@example.com/a",
        "https://u:/secret@example.com/a",
        "https://u:p@secret/w@example.com/a",
        "https://u:secret/@example.com/a",
        "https://us/er:secret@example.com/a",
        "https://us#x:secret@example.com/a",
        "https://us#secret@example.com/a",
        "https://secret#@example.com/a",
        "https://us.er#secret@example.com/a",
        "https://secret/x@example.com/a",
        "github:secret@me/a",
        "//u:secret@example.com/a",
        "github:secret#@me/a",
        "//u:secret#@example.com/a",
        "//secret#@example.com/a",
        "GitHub:secret@me/a",
        "u:secret@example.com:me/a.git",
        "git@secret@example.com:me/a.git",
        "https:/u:secret@example.com/a",
        "https://example.com:8443/a.tgz?user=me@example.com&token=secret",
        "https://u:p@example.com/a.tgz?email=me@example.com&token=secret",
        "https://example.com/a;token=secret",
    ] {
        let seen = shown(hidden);
        assert!(
            !["secret", "se", "cret", "12"]
                .iter()
                .any(|part| seen.contains(part)),
            "{hidden} is shown as {seen}"
        );
    }
    for (written, seen) in [
        ("https://u:p@example.com/a", "https://example.com/a"),
        ("https://token@example.com/a#v1", "https://example.com/a#v1"),
        (
            "https://example.com/a.tgz?t=x#v1",
            "https://example.com/a.tgz?redacted#v1",
        ),
        (
            "https://example.com/a#token=x",
            "https://example.com/a#redacted",
        ),
        (
            "https://example.com/a#main&t=x",
            "https://example.com/a#redacted",
        ),
        (
            "https://example.com/a#semver:^1&t=x",
            "https://example.com/a#redacted",
        ),
        (
            "https://example.com/a#semver:t=x",
            "https://example.com/a#redacted",
        ),
        ("me/a#token=x", "me/a#redacted"),
        ("example.com/a?token=x", "example.com/a?redacted"),
        (
            "git+ssh://git@example.com:me/a.git#v1",
            "git+ssh://example.com:me/a.git#v1",
        ),
    ] {
        assert_eq!(shown(written), seen, "{written}");
    }
    for plain in [
        "https://example.com/a#semver:>=1.2 <2",
        "https://example.com/a.git#commit=ab12",
        "https://example.com:8080/a-1.2.tgz",
        "https://example.com/@me/a@1.2.tgz",
        "git+https://example.com/a#pkg@1.0",
        "npm:@me/a@^1",
        ">=1.2 <2",
        "workspace:*",
        "file:../a",
        "me/a#main",
        "github:me/a#main",
        "github:me/a#pkg@1.0",
        "me/a#pkg@1.0",
        "git@example.com:me/a.git#v1",
        "git@server:me/a.git",
        "jsr:@me/a@^1",
        "../@me/a",
    ] {
        assert_eq!(shown(plain), plain);
    }
    assert_eq!(shown(&"x".repeat(5000)).len(), 200);
}

#[test]
fn a_rev_that_is_a_reference_is_shown_whole() {
    let current =
        "[dependencies]\na = { git = \"https://example.com/a\", rev = \"refs/pull/493/head\" }\n";
    assert_eq!(
        cargo("", current),
        ["Dependency added: a git https://example.com/a rev refs/pull/493/head"]
    );
}

#[test]
fn a_tag_that_is_no_plain_name_is_not_shown() {
    let current =
        "[dependencies]\na = { git = \"https://example.com/a\", tag = \"v1?token=secret\" }\n";
    assert_eq!(
        cargo("", current),
        ["Dependency added: a git https://example.com/a tag redacted"]
    );
}

#[test]
fn a_second_version_for_a_target_is_named() {
    let unix = "[target.'cfg(unix)'.dependencies]\na = \"1\"\n";
    let with =
        |version: &str| format!("{unix}[target.'cfg(windows)'.dependencies]\na = \"{version}\"\n");
    assert_eq!(cargo(unix, &with("2")), ["Dependency added: a 2"]);
    assert_eq!(cargo(unix, &with("1")), ["Dependency settings changed: a"]);
}

#[test]
fn a_workspace_entry_that_comes_or_goes_beside_its_use_is_a_change() {
    for section in ["dependencies", "dev-dependencies"] {
        let alone = format!("[{section}]\na = {{ workspace = true }}\n");
        let both = format!("{alone}[workspace.dependencies]\na = \"1\"\n");
        assert_eq!(
            cargo(&both, &alone),
            ["Dependency changed: a 1 → workspace"]
        );
        assert_eq!(
            cargo(&alone, &both),
            ["Dependency changed: a workspace → 1"]
        );
        assert_eq!(
            score(&[modified("Cargo.toml", &both, &alone)]).level(),
            Some(RiskLevel::Medium)
        );
    }
}

#[test]
fn a_version_beside_git_hides_no_other_commit() {
    let at = |rev: &str| {
        format!(
            "[dependencies]\na = {{ version = \"1\", git = \"https://example.com/a\", rev = \"{rev}\" }}\n"
        )
    };
    let impact = score(&[modified("Cargo.toml", &at("aaaa"), &at("bbbb"))]);
    assert_eq!(
        impact.texts(),
        [
            "Dependency changed: a 1 git https://example.com/a rev aaaa → 1 git https://example.com/a rev bbbb"
        ]
    );
    assert_eq!(impact.level(), Some(RiskLevel::Medium));
}

#[test]
fn a_dependency_through_the_workspace_table_is_named_for_its_use() {
    let table = "[workspace.dependencies]\na = \"1.2\"\n";
    let with = |section: &str| format!("[{section}]\na = {{ workspace = true }}\n{table}");
    assert_eq!(
        cargo("", &with("dependencies")),
        ["Dependency added: a 1.2"]
    );
    assert_eq!(
        cargo("", &with("dev-dependencies")),
        ["Development dependency added: a 1.2"]
    );
    // Moved into the table: only another version is a change with weight.
    let own = "[dependencies]\na = \"1.2\"\n";
    assert_eq!(
        cargo(own, &with("dependencies")),
        ["Dependency settings changed: a"]
    );
    assert_eq!(
        cargo(own, &with("dependencies").replace("1.2", "2")),
        ["Dependency changed: a 1.2 → 2"]
    );
    assert_eq!(
        cargo(&with("dependencies").replace("1.2", "2"), own),
        ["Dependency changed: a 2 → 1.2"]
    );
    let own = own.replace("dependencies", "dev-dependencies");
    assert_eq!(
        cargo(&own, &with("dev-dependencies")),
        ["Development dependency settings changed: a"]
    );
    assert_eq!(
        cargo(&own, &with("dev-dependencies").replace("1.2", "2")),
        ["Development dependency changed: a 1.2 → 2"]
    );
    assert_eq!(
        cargo(&with("dev-dependencies"), &own),
        ["Development dependency settings changed: a"]
    );
    let own = "[dependencies]\na = \"1.2\"\n";
    assert_eq!(
        cargo(own, &with("dev-dependencies")),
        ["Dependency changed: a: normal → development"]
    );
    // Already in the table, now also used.
    assert_eq!(
        cargo(table, &with("dependencies")),
        ["Dependency added: a 1.2"]
    );
    // Any member can use the table, so its version counts as normal.
    assert_eq!(
        cargo(
            &with("dev-dependencies"),
            &with("dev-dependencies").replace("1.2", "1.3")
        ),
        ["Dependency changed: a 1.2 → 1.3"]
    );
    assert_eq!(
        cargo(&with("dev-dependencies"), ""),
        ["Development dependency removed: a"]
    );
}

#[test]
fn a_byte_order_mark_and_line_ends_are_no_change() {
    let base = "[dependencies]\nserde = \"1\"\n";
    let windows = format!("\u{feff}{}", base.replace('\n', "\r\n"));
    assert_eq!(cargo(base, &windows), Vec::<String>::new());
    // The text is read, not refused.
    assert_eq!(
        cargo(base, &windows.replace('1', "2")),
        ["Dependency changed: serde 1 → 2"]
    );
}

#[test]
fn a_moved_manifest_is_compared_with_where_it_was() {
    let dir = tempdir().unwrap();
    fs::write(dir.path().join("Cargo.toml"), "[dependencies]\na = \"2\"\n").unwrap();
    let moved = |old: &str| {
        let change = ChangedFile {
            path: PathBuf::from("Cargo.toml"),
            status: "Renamed".to_string(),
            old_path: Some(PathBuf::from(old)),
            ..ChangedFile::default()
        };
        let previous = PreviousContent::Text("[dependencies]\na = \"1\"\n".to_string());
        manifest_change(dir.path(), &change, &previous)
            .unwrap()
            .difference
    };
    let ManifestDifference::Dependencies(changes) = moved("crates/a/Cargo.toml") else {
        panic!("a moved manifest is compared");
    };
    assert_eq!(changes.len(), 1);
    assert_eq!(moved("notes.toml"), ManifestDifference::Added);
}

#[test]
fn many_new_manifests_are_counted() {
    let paths: Vec<String> = (10..22)
        .map(|n| format!("crates/c{n}/Cargo.toml"))
        .collect();
    let files: Vec<File> = paths
        .iter()
        .map(|path| File {
            path,
            status: "Added",
            previous: PreviousContent::Absent,
            current: Some(""),
        })
        .collect();
    let reasons = score(&files).texts();
    assert_eq!(reasons.len(), 11);
    assert_eq!(
        reasons[10],
        ".. and 2 more new or deleted package manifests"
    );
}

#[test]
fn lock_files_alone_give_nothing() {
    assert_eq!(
        score(&[
            modified("Cargo.lock", "version = 3\n", "version = 4\n"),
            modified("package-lock.json", "{}", r#"{"a":1}"#),
        ])
        .texts(),
        Vec::<String>::new()
    );
}

#[test]
fn prospective_runs_give_nothing() {
    let file = modified("Cargo.toml", "", "[dependencies]\nserde = \"1\"\n");
    let packet = packet_of(&[file], "prospective");
    assert_eq!(packet.change_basis.manifests, Some(Vec::new()));
}

fn go(previous: &str, current: &str) -> Vec<String> {
    score(&[modified("go.mod", previous, current)]).texts()
}

/// A `go.mod` with `lines` after its head.
fn go_mod(lines: &str) -> String {
    format!("module ex.com/m\n\ngo 1.22\n\n{lines}\n")
}

#[test]
fn go_requirements_of_both_forms_are_compared() {
    let before = go_mod("require (\n\tex.com/kept v1.0.0 // why\n\tex.com/gone v1.0.0\n)");
    let after = go_mod(
        "require ex.com/kept v1.1.0\n// require ex.com/comment v1.0.0\n\
         require (\n\n\t// own line\n\t\"ex.com/new\" `v0.1.0`\n)\nrequire ()",
    );
    assert_eq!(
        go(&before, &after),
        [
            "Dependency removed: ex.com/gone",
            "Dependency changed: ex.com/kept v1.0.0 → v1.1.0",
            "Dependency added: ex.com/new v0.1.0",
        ]
    );
    // One line or a block, in any order, with CRLF: the same.
    let block = go_mod("require (\n\tex.com/a v1.0.0\n\tex.com/b v1.0.0\n)");
    let lines = go_mod("require ex.com/b v1.0.0\nrequire ex.com/a v1.0.0 // text");
    assert!(go(&block, &lines.replace('\n', "\r\n")).is_empty());
    // Another major version is another module.
    assert_eq!(
        go(
            &go_mod("require ex.com/a v1.0.0"),
            &go_mod("require ex.com/a/v2 v2.0.0")
        ),
        [
            "Dependency removed: ex.com/a",
            "Dependency added: ex.com/a/v2 v2.0.0",
        ]
    );
}

#[test]
fn go_indirect_is_a_setting() {
    let direct = go_mod("require ex.com/a v1.0.0");
    let indirect = go_mod("require ex.com/a v1.0.0 // indirect");
    assert_eq!(
        go(&direct, &indirect),
        ["Dependency settings changed: ex.com/a"]
    );
    assert_eq!(go("", &indirect), ["Dependency added: ex.com/a v1.0.0"]);
    let with_reason = go_mod("require ex.com/a v1.0.0 // indirect; for tests");
    assert!(go(&indirect, &with_reason).is_empty());
    // Not the marker.
    let other = go_mod("require ex.com/a v1.0.0 // indirectly used");
    assert!(go(&direct, &other).is_empty());
}

#[test]
fn go_replace_changes_what_is_required() {
    let plain = go_mod("require ex.com/a v1.0.0");
    let with = |line: &str| go_mod(&format!("require ex.com/a v1.0.0\n{line}"));
    let folder = with("replace ex.com/a => ../a");
    assert_eq!(
        go(&plain, &folder),
        ["Dependency changed: ex.com/a v1.0.0 → v1.0.0 => ../a"]
    );
    assert_eq!(
        go(&folder, &plain),
        ["Dependency changed: ex.com/a v1.0.0 => ../a → v1.0.0"]
    );
    let fork = with("replace (\n\tex.com/a v1.0.0 => ex.com/fork v1.2.0\n)");
    assert_eq!(
        go(&plain, &fork),
        ["Dependency changed: ex.com/a v1.0.0 → v1.0.0 => ex.com/fork v1.2.0"]
    );
    // Of another version, or of a module that is not required.
    assert!(go(&plain, &with("replace ex.com/a v0.9.0 => ../a")).is_empty());
    assert!(go(&plain, &with("replace ex.com/other => ../other")).is_empty());
}

#[test]
fn go_lines_that_require_nothing_give_no_reason() {
    let plain = go_mod("require ex.com/a v1.0.0");
    let more = go_mod(
        "require ex.com/a v1.0.0\nexclude ex.com/a v1.1.0\ntoolchain go1.22.1\n\
         retract [v0.1.0, v0.2.0]\nretract v0.3.0\ntool ex.com/a/cmd\ngodebug x=1",
    );
    assert!(go(&plain, &more.replace("go 1.22", "go 1.23")).is_empty());
}

#[test]
fn go_mod_that_cannot_be_read_gives_no_guess() {
    let good = go_mod("require ex.com/a v1.0.0");
    for bad in [
        "require (\n\tex.com/b v1.0.0",
        "require ex.com/b",
        "require ex.com/b 1.0.0",
        "require ex.com/b v1.0.0 extra",
        "require ex.com/b v1.0.0 /* no */",
        "require \"ex.com/b v1.0.0",
        "replace ex.com/a => ex.com/b",
        "replace ex.com/a => ../x\nreplace ex.com/a => ../y",
        "requires ex.com/b v1.0.0",
        ")",
        "require https://user:secret@ex.com/b v1.0.0",
        "require user:secret@ex.com/b v1.0.0",
        "replace ex.com/a => https://user:secret@ex.com/b v1.0.0",
    ] {
        let current = go_mod(bad);
        assert_eq!(compare_texts(Format::Go, &good, &current), None, "{bad}");
        assert!(go(&good, &current).is_empty(), "{bad}");
    }
    // The control: the same file without the bad line is read.
    assert_eq!(compare_texts(Format::Go, &good, &good), Some(Vec::new()));
}

#[test]
fn a_new_go_mod_is_named() {
    let added = File {
        status: "Added",
        previous: PreviousContent::Absent,
        ..modified("tools/go.mod", "", "module ex.com/m/tools\n")
    };
    assert_eq!(
        score(&[added]).texts(),
        ["New package manifest: tools/go.mod"]
    );
}
