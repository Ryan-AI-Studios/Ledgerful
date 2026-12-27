use crate::state::layout::STATE_DIR;
use crate::watch::WatchError;
use camino::Utf8Path;
use globset::{Glob, GlobSet, GlobSetBuilder};
use std::borrow::Cow;

pub struct EventFilter {
    ignore_set: GlobSet,
}

/// On Windows a folder `Target` is `target`, and so for a pattern. `globset`
/// itself would fold ASCII letters only.
fn folded(text: &str) -> Cow<'_, str> {
    if cfg!(windows) {
        Cow::Owned(text.to_lowercase())
    } else {
        Cow::Borrowed(text)
    }
}

fn pattern(glob: &str) -> Result<Glob, globset::Error> {
    Glob::new(&folded(glob))
}

impl EventFilter {
    pub fn new(extra_patterns: &[String]) -> Result<Self, WatchError> {
        let mut builder = GlobSetBuilder::new();

        // Default ignores
        builder.add(pattern("**/target/**")?);
        builder.add(pattern("**/node_modules/**")?);
        builder.add(pattern(&format!("**/{}/**", STATE_DIR))?);
        builder.add(pattern(&format!("**/{}*", STATE_DIR))?);

        // Editor temp files
        builder.add(pattern("**/*.tmp")?);
        builder.add(pattern("**/.*.swp")?);
        builder.add(pattern("**/.*.swx")?);
        builder.add(pattern("**/~*")?);
        for extra in extra_patterns {
            builder.add(pattern(extra)?);
        }

        Ok(Self {
            ignore_set: builder.build()?,
        })
    }

    pub fn is_allowed<P: AsRef<Utf8Path>>(&self, path: P) -> bool {
        let path = path.as_ref();
        !self.ignore_set.is_match(&*folded(path.as_str()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_filter_ignores() {
        let filter = EventFilter::new(&[]).unwrap();

        // Should be ignored
        assert!(!filter.is_allowed("target/debug/ledgerful"));
        assert!(!filter.is_allowed("node_modules/some-pkg/index.js"));
        assert!(!filter.is_allowed(".ledgerful/config.toml"));
        assert!(!filter.is_allowed("src/main.rs.tmp"));
        assert!(!filter.is_allowed("src/.main.rs.swp"));

        // Should be allowed
        assert!(filter.is_allowed("src/main.rs"));
        assert!(filter.is_allowed("Cargo.toml"));
        assert!(filter.is_allowed("tests/common/mod.rs"));
    }

    #[test]
    fn letter_case_of_ignored_paths() {
        let filter = EventFilter::new(&["Generated/**".to_string()]).unwrap();
        assert!(!filter.is_allowed("Generated/app.js"));
        assert_eq!(filter.is_allowed("generated/app.js"), !cfg!(windows));
        let filter = EventFilter::new(&["übung/**".to_string(), "Ärger/**".to_string()]).unwrap();
        assert!(!filter.is_allowed("übung/app.js"));
        assert_eq!(filter.is_allowed("Übung/app.js"), !cfg!(windows));
        assert_eq!(filter.is_allowed("ärger/app.js"), !cfg!(windows));
        assert!(filter.is_allowed("src/App/Button.tsx"));
        assert_eq!(filter.is_allowed("Target/debug/app"), !cfg!(windows));
    }

    #[test]
    fn test_filter_uses_extra_patterns() {
        let filter = EventFilter::new(&["dist/**".to_string()]).unwrap();
        assert!(!filter.is_allowed("dist/app.js"));
        assert!(filter.is_allowed("src/app.js"));
    }
}
