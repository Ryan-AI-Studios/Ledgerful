//! Failure-path wording for `ARCHITECTURE_STORAGE_UNAVAILABLE`.
//!
//! The native reader refuses any path spelling that differs from the
//! filesystem's own, including a Windows 8.3 short name. The refusal stays;
//! this module only names a confirmed short-name component in the message.

use crate::state::layout::Layout;
use std::fmt::Display;
#[cfg(any(windows, test))]
use std::path::Path;

/// Compose the refusal line. Without a component it is the historical message,
/// byte for byte. The component is `Debug`-quoted so it cannot split the line.
pub(super) fn storage_unavailable_message(db: impl Display, short_name: Option<&str>) -> String {
    let message = format!(
        "ARCHITECTURE_STORAGE_UNAVAILABLE: could not qualify a passive SQLite read at {db}"
    );
    match short_name {
        Some(component) => format!(
            "{message}; path component {component:?} is a Windows 8.3 short name; run from the full long path"
        ),
        None => message,
    }
}

/// Return the first component of `given` that a short-name expansion rewrote,
/// but only when that expansion lands on the same directory as `canonical`
/// and the component is the filesystem's own short name (`short`, the 8.3
/// spelling of `canonical`) for that directory. A junction or other redirect
/// leaves `expanded` different from `canonical`; a spelling Win32 merely
/// normalizes, such as a trailing dot, is not in `short`. Neither is named.
/// Drive and UNC prefixes compare the same with or without the `\\?\` form.
#[cfg(any(windows, test))]
fn short_name_component(
    given: &Path,
    expanded: &Path,
    canonical: &Path,
    short: &Path,
) -> Option<String> {
    use std::path::{Component, Prefix};

    fn folded(path: &Path) -> Vec<String> {
        path.components()
            .map(|part| match part {
                Component::Prefix(prefix) => match prefix.kind() {
                    Prefix::Disk(drive) | Prefix::VerbatimDisk(drive) => {
                        format!("{}:", char::from(drive).to_ascii_lowercase())
                    }
                    Prefix::UNC(server, share) | Prefix::VerbatimUNC(server, share) => format!(
                        "unc:{}/{}",
                        server.to_string_lossy().to_lowercase(),
                        share.to_string_lossy().to_lowercase()
                    ),
                    _ => part.as_os_str().to_string_lossy().to_lowercase(),
                },
                _ => part.as_os_str().to_string_lossy().to_lowercase(),
            })
            .collect()
    }
    let (given_parts, expanded_parts) = (folded(given), folded(expanded));
    let (canonical_parts, short_parts) = (folded(canonical), folded(short));
    if given_parts.len() != expanded_parts.len()
        || short_parts.len() != canonical_parts.len()
        || expanded_parts != canonical_parts
    {
        return None;
    }
    // Skip differences Win32 only normalizes (such as a trailing dot) and name
    // the first component that is the filesystem's own short name.
    let index = (0..given_parts.len()).find(|&index| {
        given_parts[index] != expanded_parts[index]
            && given_parts[index] == short_parts[index]
            && short_parts[index] != canonical_parts[index]
    })?;
    given
        .components()
        .nth(index)
        .map(|part| part.as_os_str().to_string_lossy().into_owned())
}

/// Name a confirmed 8.3 component of the checkout or state path, if any.
/// Called only after the reader has already refused the layout.
#[cfg(windows)]
pub(super) fn short_name_in_layout(layout: &Layout) -> Option<String> {
    [layout.root.clone(), layout.state_subdir()]
        .iter()
        .find_map(|path| {
            let given = path.as_std_path();
            let expanded = long_path_name(given)?;
            let canonical = dunce::canonicalize(given).ok()?;
            let short = short_path_name(&canonical)?;
            short_name_component(given, &expanded, &canonical, &short)
        })
}

#[cfg(not(windows))]
pub(super) fn short_name_in_layout(_layout: &Layout) -> Option<String> {
    None
}

/// Expand 8.3 short names without resolving links. `None` on any failure.
#[cfg(windows)]
fn long_path_name(path: &Path) -> Option<std::path::PathBuf> {
    convert_path(
        path,
        windows_sys::Win32::Storage::FileSystem::GetLongPathNameW,
    )
}

/// The filesystem's own 8.3 spelling of each component that has one.
#[cfg(windows)]
fn short_path_name(path: &Path) -> Option<std::path::PathBuf> {
    convert_path(
        path,
        windows_sys::Win32::Storage::FileSystem::GetShortPathNameW,
    )
}

#[cfg(windows)]
fn convert_path(
    path: &Path,
    convert: unsafe extern "system" fn(*const u16, *mut u16, u32) -> u32,
) -> Option<std::path::PathBuf> {
    use std::os::windows::ffi::{OsStrExt, OsStringExt};

    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut out = vec![0_u16; 32_768];
    let capacity = u32::try_from(out.len()).ok()?;
    // SAFETY: `wide` is NUL-terminated and outlives the synchronous call; `out`
    // is writable for exactly `capacity` UTF-16 units. `convert` is
    // GetLongPathNameW or GetShortPathNameW, which share this contract.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let len = unsafe { convert(wide.as_ptr(), out.as_mut_ptr(), capacity) };
    let len = usize::try_from(len).ok()?;
    if len == 0 || len >= out.len() {
        return None;
    }
    out.truncate(len);
    Some(std::ffi::OsString::from_wide(&out).into())
}

#[cfg(test)]
mod tests {
    use super::*;

    const DB: &str = "/Users/RUNNER~1/work/.ledgerful/state/ledger.db";
    const TODAY: &str = "ARCHITECTURE_STORAGE_UNAVAILABLE: could not qualify a passive SQLite read at /Users/RUNNER~1/work/.ledgerful/state/ledger.db";

    /// The rows below spell `short` as the filesystem would: the given alias
    /// where one exists, otherwise the long name.
    fn named(given: &str, expanded: &str, canonical: &str) -> Option<String> {
        named_with_short(given, expanded, canonical, given)
    }

    fn named_with_short(
        given: &str,
        expanded: &str,
        canonical: &str,
        short: &str,
    ) -> Option<String> {
        short_name_component(
            Path::new(given),
            Path::new(expanded),
            Path::new(canonical),
            Path::new(short),
        )
    }

    #[test]
    fn architecture_storage_unavailable_names_nothing_for_a_trailing_dot() {
        // Win32 drops a trailing dot, so the expansion lands on the canonical
        // path, but `repo.` is not the filesystem's short name for `repo`.
        assert_eq!(
            named_with_short(
                "/a/repo./state",
                "/a/repo/state",
                "/a/repo/state",
                "/a/repo/state"
            ),
            None
        );
    }

    #[test]
    fn architecture_storage_unavailable_names_an_alias_after_a_trailing_dot() {
        // The normalized `dev.` is skipped; the later real alias is named.
        assert_eq!(
            named_with_short(
                "/a/dev./RUNNER~1/work",
                "/a/dev/runneradmin/work",
                "/a/dev/runneradmin/work",
                "/a/dev/RUNNER~1/work"
            )
            .as_deref(),
            Some("RUNNER~1")
        );
    }

    #[cfg(windows)]
    #[test]
    fn architecture_storage_unavailable_names_a_verbatim_short_component() {
        // GetLongPathNameW keeps a `\\?\` prefix that dunce::canonicalize drops;
        // both spellings name the same disk, so the alias is still named.
        assert_eq!(
            named_with_short(
                r"\\?\C:\Users\RUNNER~1\work",
                r"\\?\C:\Users\runneradmin\work",
                r"C:\Users\runneradmin\work",
                r"C:\Users\RUNNER~1\work",
            )
            .as_deref(),
            Some("RUNNER~1")
        );
    }

    #[test]
    fn architecture_storage_unavailable_names_the_respelled_component() {
        // A confirmed expansion that lands on the canonical path names the alias.
        assert_eq!(
            named(
                "/Users/RUNNER~1/work",
                "/Users/runneradmin/work",
                "/Users/runneradmin/work"
            )
            .as_deref(),
            Some("RUNNER~1")
        );
        // Two rewritten components: only the first is named.
        assert_eq!(
            named(
                "/Users/RUNNER~1/PROGRA~1/work",
                "/Users/runneradmin/Program Files/work",
                "/Users/runneradmin/Program Files/work"
            )
            .as_deref(),
            Some("RUNNER~1")
        );
        // Equal paths, case-only differences and unequal depths name nothing.
        assert_eq!(named("/a/b/work", "/a/b/work", "/a/b/work"), None);
        assert_eq!(named("/a/B/work", "/a/b/work", "/a/b/work"), None);
        assert_eq!(named("/a/B~1/work", "/a/b-long", "/a/b-long"), None);
        assert_eq!(named("/a/B~1", "/a/b-long", "/x/a/b-long"), None);
        // Same-depth junction: the expansion keeps the link name, so it does
        // not land on the canonical target and nothing is named.
        assert_eq!(
            named("/a/link/work", "/a/link/work", "/a/target/work"),
            None
        );
        // An expansion that does not land on the canonical path is inconclusive.
        assert_eq!(
            named("/a/LINK~1/work", "/a/link-long/work", "/a/target/work"),
            None
        );

        assert_eq!(storage_unavailable_message(DB, None), TODAY);
        let hinted = storage_unavailable_message(DB, Some("RUNNER~1"));
        assert!(hinted.starts_with(TODAY), "{hinted}");
        assert!(hinted.contains("\"RUNNER~1\""), "{hinted}");
        assert!(!hinted.contains('\n'), "{hinted}");
        let hostile = storage_unavailable_message(DB, Some("A~1\nforged line"));
        assert!(!hostile.contains('\n'), "{hostile}");
    }
}
