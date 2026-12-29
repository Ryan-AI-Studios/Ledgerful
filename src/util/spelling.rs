//! Paths as the file system spells them.

use std::path::Path;

/// `path`, relative to `root` with `/`, with every part that exists spelled as
/// in its folder listing. From the first missing part on it stays as given, so
/// where letter case counts nothing changes.
pub(crate) fn spelled_on_disk(root: &Path, path: &str) -> String {
    let mut current = root.to_path_buf();
    let mut spelled: Vec<String> = Vec::new();
    let mut segments = path.split('/');
    for segment in segments.by_ref() {
        let Some(name) = listed_name(&current, segment) else {
            spelled.push(segment.to_string());
            break;
        };
        current.push(&name);
        spelled.push(name);
    }
    spelled.extend(segments.map(str::to_string));
    spelled.join("/")
}

fn listed_name(folder: &Path, segment: &str) -> Option<String> {
    std::fs::symlink_metadata(folder.join(segment)).ok()?;
    let names: Vec<String> = std::fs::read_dir(folder)
        .ok()?
        .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
        .collect();
    let lower = segment.to_lowercase();
    names
        .iter()
        .find(|name| *name == segment)
        .or_else(|| names.iter().find(|name| name.to_lowercase() == lower))
        .cloned()
}
