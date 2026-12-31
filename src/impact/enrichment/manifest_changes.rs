//! Which declared dependencies of each changed `Cargo.toml`, `package.json` and
//! `go.mod` differ from the previous version (0769, 0872).

use crate::impact::enrichment::{EnrichmentContext, EnrichmentProvider, previous_version};
use crate::impact::packet::{
    ChangedFile, DependencyChange, DependencyEdit, DependencyKind, ImpactPacket, ManifestChange,
    ManifestDifference, PreviousContent, primary_changes,
};
use crate::util::fs::read_to_string_with_encoding;
use crate::util::text::truncate_chars;
use miette::Result;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

mod go_mod;
#[cfg(test)]
mod tests;

pub struct ManifestChangeProvider;

impl EnrichmentProvider for ManifestChangeProvider {
    fn name(&self) -> &'static str {
        "Manifest Change Enrichment Provider"
    }

    fn enrich(&self, context: &EnrichmentContext, packet: &mut ImpactPacket) -> Result<()> {
        load(&context.project_root, packet);
        Ok(())
    }
}

/// Fill `packet.change_basis.manifests`. Does nothing when already filled.
pub(crate) fn load(project_root: &Path, packet: &mut ImpactPacket) {
    if packet.change_basis.manifests.is_some() {
        return;
    }
    // Prospective paths have no edit to compare.
    let manifests = if packet.analysis_mode == "prospective" {
        Vec::new()
    } else {
        previous_version::load(project_root, packet);
        compare(project_root, packet)
    };
    packet.change_basis.manifests = Some(manifests);
}

fn compare(project_root: &Path, packet: &ImpactPacket) -> Vec<ManifestChange> {
    let Some(files) = packet.change_basis.files.as_ref() else {
        return Vec::new();
    };
    primary_changes(&packet.changes)
        .into_iter()
        .filter_map(|change| {
            let basis = files.get(&change.path)?;
            manifest_change(project_root, change, &basis.previous)
        })
        .collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Format {
    Cargo,
    Npm,
    Go,
}

impl Format {
    fn of(path: &Path) -> Option<Self> {
        match path.file_name()?.to_str()? {
            "Cargo.toml" => Some(Self::Cargo),
            "package.json" => Some(Self::Npm),
            "go.mod" => Some(Self::Go),
            _ => None,
        }
    }
}

/// `None` when the file is no manifest before or after the change.
fn manifest_change(
    project_root: &Path,
    change: &ChangedFile,
    previous: &PreviousContent,
) -> Option<ManifestChange> {
    let old_path = change.old_path.as_deref().unwrap_or(change.path.as_path());
    let was = Format::of(old_path);
    let Some(format) = Format::of(&change.path) else {
        // Renamed to something that is no manifest.
        was?;
        return Some(ManifestChange {
            path: old_path.to_path_buf(),
            difference: ManifestDifference::Deleted,
        });
    };
    let difference = if change.status == "Deleted" {
        ManifestDifference::Deleted
    } else if was != Some(format) || *previous == PreviousContent::Absent {
        ManifestDifference::Added
    } else {
        let found = match previous {
            PreviousContent::Text(previous) => {
                read_to_string_with_encoding(&project_root.join(&change.path))
                    .ok()
                    .and_then(|current| compare_texts(format, previous, &current))
            }
            PreviousContent::Absent | PreviousContent::Unknown => None,
        };
        ManifestDifference::Dependencies(found.unwrap_or_default())
    };
    Some(ManifestChange {
        path: change.path.clone(),
        difference,
    })
}

/// `None` when a side does not parse.
fn compare_texts(format: Format, previous: &str, current: &str) -> Option<Vec<DependencyChange>> {
    let parse = match format {
        Format::Cargo => cargo_declarations,
        Format::Npm => npm_declarations,
        Format::Go => go_mod::go_declarations,
    };
    Some(differences(&parse(previous)?, &parse(current)?))
}

/// One declaration of a dependency.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Declaration {
    kind: DependencyKind,
    /// The table that holds it.
    place: String,
    /// What a reason shows, without credentials.
    requirement: String,
    /// All that is declared, as written but in one order. Never shown.
    settings: BTreeMap<String, String>,
}

/// By dependency name.
type Declarations = BTreeMap<String, Vec<Declaration>>;

/// The place of `workspace.dependencies`: it declares, but uses nothing.
const WORKSPACE: &str = "workspace";

/// The requirement of a dependency that takes it from the workspace.
const INHERITED: &str = "workspace";

/// The longest part of a requirement that a reason shows.
const MAX_SHOWN: usize = 200;

/// Stands for a URL that is not plain.
const HIDDEN_URL: &str = "a URL that is not shown";

const CARGO_SECTIONS: [(&str, DependencyKind); 3] = [
    ("dependencies", DependencyKind::Normal),
    ("build-dependencies", DependencyKind::Build),
    ("dev-dependencies", DependencyKind::Development),
];

const NPM_SECTIONS: [(&str, DependencyKind); 4] = [
    ("dependencies", DependencyKind::Normal),
    ("optionalDependencies", DependencyKind::Normal),
    ("peerDependencies", DependencyKind::Normal),
    ("devDependencies", DependencyKind::Development),
];

fn cargo_declarations(text: &str) -> Option<Declarations> {
    let document = toml::from_str::<toml::Table>(text).ok()?;
    let mut found = Declarations::new();
    for (section, kind) in CARGO_SECTIONS {
        add_cargo_table(&mut found, document.get(section), kind, section)?;
    }
    if let Some(targets) = document.get("target") {
        for (target, tables) in targets.as_table()? {
            let tables = tables.as_table()?;
            for (section, kind) in CARGO_SECTIONS {
                let place = format!("{target}.{section}");
                add_cargo_table(&mut found, tables.get(section), kind, &place)?;
            }
        }
    }
    if let Some(workspace) = document.get("workspace") {
        let table = workspace.as_table()?.get("dependencies");
        add_cargo_table(&mut found, table, DependencyKind::Normal, WORKSPACE)?;
    }
    Some(found)
}

fn add_cargo_table(
    found: &mut Declarations,
    table: Option<&toml::Value>,
    kind: DependencyKind,
    place: &str,
) -> Option<()> {
    let Some(table) = table else {
        return Some(());
    };
    for (name, value) in table.as_table()? {
        let mut settings = BTreeMap::new();
        let requirement = match value {
            toml::Value::String(version) => {
                settings.insert("version".to_string(), version.clone());
                shown(version)
            }
            toml::Value::Table(detail) => {
                settings.extend(
                    detail
                        .iter()
                        .filter_map(|(key, value)| cargo_setting(key, value)),
                );
                cargo_requirement(detail)
            }
            _ => return None,
        };
        found.entry(name.clone()).or_default().push(Declaration {
            kind,
            place: place.to_string(),
            requirement,
            settings,
        });
    }
    Some(())
}

/// `None` for a value that says what leaving the key out says.
fn cargo_setting(key: &str, value: &toml::Value) -> Option<(String, String)> {
    let key = if key == "default_features" {
        "default-features"
    } else {
        key
    };
    let value = match value {
        toml::Value::String(text) => text.clone(),
        toml::Value::Boolean(true) if key == "default-features" => return None,
        toml::Value::Boolean(false) if key == "optional" => return None,
        toml::Value::Array(items) if items.is_empty() => return None,
        // The order of features means nothing.
        toml::Value::Array(items) => items
            .iter()
            .map(ToString::to_string)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect::<Vec<_>>()
            .join(","),
        other => other.to_string(),
    };
    Some((key.to_string(), value))
}

fn cargo_requirement(detail: &toml::Table) -> String {
    let text = |key: &str| detail.get(key).and_then(toml::Value::as_str);
    let mut parts: Vec<String> = text("version").map(shown).into_iter().collect();
    if let Some(url) = text("git") {
        parts.push(format!("git {}", shown(url)));
        for key in ["rev", "tag", "branch"] {
            if let Some(name) = text(key) {
                // Enough of a commit id to tell two apart. A rev can also be a
                // reference such as `refs/pull/1/head`.
                let is_commit = key == "rev" && name.chars().all(|c| c.is_ascii_hexdigit());
                let length = if is_commit { 12 } else { MAX_SHOWN };
                let name = if is_plain(name) { name } else { "redacted" };
                parts.push(format!("{key} {}", truncate_chars(name, length)));
            }
        }
    }
    if parts.is_empty() {
        if let Some(path) = text("path") {
            parts.push(format!("path {}", shown(path)));
        } else if detail.get("workspace").and_then(toml::Value::as_bool) == Some(true) {
            parts.push(INHERITED.to_string());
        } else {
            // Cargo takes any version then.
            parts.push("*".to_string());
        }
    }
    parts.join(" ")
}

/// What a reason shows of a requirement. A URL is shown only when it is plain, so
/// that no secret is taken for a part of it, and never with its user or query.
fn shown(written: &str) -> String {
    let (text, fragment) = match written.find('#') {
        Some(at) => written.split_at(at),
        None => (written, ""),
    };
    let text = match written.split_once("://") {
        Some((scheme, rest)) => match plain_url(rest) {
            Some(url) if scheme.chars().all(is_scheme_char) => format!("{scheme}://{url}"),
            _ => return HIDDEN_URL.to_string(),
        },
        None if can_hold_a_user(written) => return HIDDEN_URL.to_string(),
        None => without_query(text),
    };
    let fragment = if names_a_version(fragment) {
        fragment
    } else {
        "#redacted"
    };
    truncate_chars(&format!("{text}{fragment}"), MAX_SHOWN)
}

fn is_scheme_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.')
}

/// A character that a host, a path or the name of a branch is made of.
fn is_plain_char(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '.' | '-' | '_' | '~' | '+' | '%' | '/' | '@')
}

/// Whether an `@` in text without `://` can end a user or a token. It cannot in
/// the known forms that hold one, such as `npm:@me/a@^1`, `git@host:me/a` and
/// `me/a#pkg@1.0`.
fn can_hold_a_user(written: &str) -> bool {
    const LOCAL: [&str; 9] = [
        "npm:",
        "jsr:",
        "workspace:",
        "file:",
        "link:",
        "portal:",
        "patch:",
        "./",
        "../",
    ];
    if !written.contains('@') || LOCAL.iter().any(|start| written.starts_with(start)) {
        return false;
    }
    let source = written.split('#').next().unwrap_or("");
    if let Some(remote) = source.strip_prefix("git@") {
        return !remote
            .split_once(':')
            .is_some_and(|(host, path)| is_plain(host) && is_plain(path))
            || remote.contains('@');
    }
    let source = ["github:", "gitlab:", "bitbucket:"]
        .iter()
        .find_map(|host| source.strip_prefix(host))
        .unwrap_or(source);
    // Only `owner/repo` can have the `@` in what follows `#`.
    !source
        .split_once('/')
        .is_some_and(|(owner, repo)| !owner.is_empty() && !repo.contains('/'))
        || !is_plain(source)
        || source.contains('@')
}

fn without_query(text: &str) -> String {
    match text.split_once('?') {
        Some((before, _)) => format!("{before}?redacted"),
        None => text.to_string(),
    }
}

/// Host, port and path of what follows `://`. `None` when a password with a bare
/// `/`, `?`, `#` or `@` can be taken for one of them.
fn plain_url(rest: &str) -> Option<String> {
    let (authority, tail) = match rest.find(['/', '?', '#']) {
        Some(at) => rest.split_at(at),
        None => (rest, ""),
    };
    let (user, host) = match authority.rsplit_once('@') {
        Some((user, host)) => (Some(user), host),
        None => (None, authority),
    };
    // A later `@` can be the real one, unless this is a full host with a path and
    // without a port or a user with a password.
    let holds_no_secret = user.is_none_or(|user| user == "git");
    let (name, port) = host.split_once(':').unwrap_or((host, ""));
    let is_full_host = name.contains('.') && !host.contains(':') && tail.starts_with('/');
    if tail.contains('@') && !(holds_no_secret && is_full_host) {
        return None;
    }
    // `git@host:owner/repo` has a path in the place of the port.
    let port_is_plain =
        port.chars().all(|c| c.is_ascii_digit()) || user == Some("git") && is_plain(port);
    let path = tail.split('#').next().unwrap_or("");
    let (path, query) = path.split_once('?').unwrap_or((path, ""));
    let plain = is_plain(name) && port_is_plain && is_plain(path) && !query.contains('@');
    plain.then(|| {
        let query = if query.is_empty() { "" } else { "?redacted" };
        format!("{host}{path}{query}")
    })
}

fn is_plain(text: &str) -> bool {
    text.chars().all(is_plain_char)
}

/// Whether what follows `#` is a plain name or a known way to name a version.
fn names_a_version(fragment: &str) -> bool {
    let name = fragment.strip_prefix('#').unwrap_or(fragment);
    if let Some(range) = name.strip_prefix("semver:") {
        // `>=1` compares; `token=1` would be a name with a value.
        let mut before = ' ';
        return range.chars().all(|c| {
            let after_name = c == '=' && before.is_alphanumeric();
            before = c;
            !after_name
                && (is_plain_char(c) || matches!(c, '^' | '<' | '>' | '=' | '*' | '|' | ' '))
        });
    }
    ["commit=", "tag=", "branch=", "head="]
        .iter()
        .find_map(|key| name.strip_prefix(key))
        .map_or_else(|| is_plain(name), is_plain)
}

fn npm_declarations(text: &str) -> Option<Declarations> {
    let document = serde_json::from_str::<serde_json::Value>(text).ok()?;
    let document = document.as_object()?;
    let mut found = Declarations::new();
    for (section, kind) in NPM_SECTIONS {
        let Some(table) = document.get(section) else {
            continue;
        };
        for (name, value) in table.as_object()? {
            let written = value.as_str()?;
            found.entry(name.clone()).or_default().push(Declaration {
                kind,
                place: section.to_string(),
                requirement: shown(written),
                settings: BTreeMap::from([("version".to_string(), written.to_string())]),
            });
        }
    }
    Some(found)
}

fn differences(previous: &Declarations, current: &Declarations) -> Vec<DependencyChange> {
    let names: BTreeSet<&String> = previous.keys().chain(current.keys()).collect();
    let mut changes = Vec::new();
    for name in names {
        let old = previous.get(name).map_or(&[][..], Vec::as_slice);
        let new = current.get(name).map_or(&[][..], Vec::as_slice);
        changes.extend(
            edits(old, new)
                .into_iter()
                .map(|(kind, edit)| DependencyChange {
                    name: name.clone(),
                    kind,
                    edit,
                }),
        );
    }
    changes
}

/// How the declarations of one dependency changed, each difference once.
fn edits(old: &[Declaration], new: &[Declaration]) -> BTreeSet<(DependencyKind, DependencyEdit)> {
    let mut found = BTreeSet::new();
    // A dependency that is new or gone is one change, however often it is
    // declared.
    if old.is_empty() {
        if let Some(first) = strongest(new) {
            let requirement = version_of(new, first);
            found.insert((first.kind, DependencyEdit::Added { requirement }));
        }
        return found;
    }
    if new.is_empty() {
        if let Some(first) = strongest(old) {
            found.insert((first.kind, DependencyEdit::Removed));
        }
        return found;
    }

    let mut before = old.to_vec();
    let mut after = new.to_vec();
    // What is the same on both sides is no change.
    pair(&mut before, &mut after, |a, b| a == b);
    // An entry of the workspace that comes or goes is no partner for another one.
    // Without the entry the version comes from another file. Otherwise the reason
    // of the dependency that it serves says what changed.
    if !in_workspace(new) {
        before.retain(|gone| {
            if gone.place == WORKSPACE && inherits(new) {
                let (old, new) = (gone.requirement.clone(), INHERITED.to_string());
                found.insert((gone.kind, DependencyEdit::Changed { old, new }));
                return false;
            }
            gone.place != WORKSPACE || !inherits(old)
        });
    }
    if !in_workspace(old) {
        after.retain(|added| {
            if added.place == WORKSPACE && inherits(old) {
                let (old, new) = (INHERITED.to_string(), added.requirement.clone());
                found.insert((added.kind, DependencyEdit::Changed { old, new }));
                return false;
            }
            added.place != WORKSPACE || !inherits(new)
        });
    }
    let mut pairs = pair(&mut before, &mut after, |a, b| {
        a.kind == b.kind && a.place == b.place
    });
    pairs.extend(pair(&mut before, &mut after, |a, b| a.kind == b.kind));
    // What is left on both sides moved between sections.
    pairs.extend(pair(&mut before, &mut after, |_, _| true));

    for (was, is) in pairs {
        let edit = if was.kind != is.kind {
            DependencyEdit::Moved { from: was.kind }
        } else {
            let (before, after) = (version_of(old, &was), version_of(new, &is));
            if before == after {
                DependencyEdit::Settings
            } else {
                DependencyEdit::Changed {
                    old: before,
                    new: after,
                }
            }
        };
        found.insert((is.kind, edit));
    }
    // One more table for a use and a version that were there is a setting, and so is
    // one fewer.
    for gone in before {
        let edit = if used(new, &gone) {
            DependencyEdit::Settings
        } else {
            DependencyEdit::Removed
        };
        found.insert((gone.kind, edit));
    }
    for added in after {
        let requirement = version_of(new, &added);
        let is_known = old.iter().any(|d| version_of(old, d) == requirement);
        let edit = if used(old, &added) && is_known {
            DependencyEdit::Settings
        } else {
            DependencyEdit::Added { requirement }
        };
        found.insert((added.kind, edit));
    }

    // Another reason of the same section already says that it changed.
    let told: Vec<DependencyKind> = found
        .iter()
        .filter(|(_, edit)| *edit != DependencyEdit::Settings)
        .map(|(kind, _)| *kind)
        .collect();
    found.retain(|(kind, edit)| *edit != DependencyEdit::Settings || !told.contains(kind));
    found
}

/// The requirement of `declaration`, which the workspace table of the same file
/// can give.
fn version_of(side: &[Declaration], declaration: &Declaration) -> String {
    side.iter()
        .find(|d| d.place == WORKSPACE && declaration.requirement == INHERITED)
        .unwrap_or(declaration)
        .requirement
        .clone()
}

/// The declaration that names the use: one of the workspace only when no other
/// uses the dependency.
fn strongest(side: &[Declaration]) -> Option<&Declaration> {
    side.iter().min_by_key(|d| (d.place == WORKSPACE, d.kind))
}

/// Take the pairs that `alike` accepts out of both sides.
fn pair(
    before: &mut Vec<Declaration>,
    after: &mut Vec<Declaration>,
    alike: impl Fn(&Declaration, &Declaration) -> bool,
) -> Vec<(Declaration, Declaration)> {
    let mut pairs = Vec::new();
    before.retain(|old| {
        let at = after.iter().position(|new| alike(old, new));
        if let Some(at) = at {
            pairs.push((old.clone(), after.remove(at)));
        }
        at.is_none()
    });
    pairs
}

fn in_workspace(side: &[Declaration]) -> bool {
    side.iter().any(|d| d.place == WORKSPACE)
}

/// Whether a use of the dependency takes its version from the workspace.
fn inherits(side: &[Declaration]) -> bool {
    side.iter().any(|d| d.requirement == INHERITED)
}

/// Whether `side` already uses the dependency the way `declaration` does.
fn used(side: &[Declaration], declaration: &Declaration) -> bool {
    side.iter().any(|other| {
        other.kind == declaration.kind
            && (declaration.place == WORKSPACE || other.place != WORKSPACE)
    })
}
