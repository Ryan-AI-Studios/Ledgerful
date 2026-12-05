/// Rules written by `ledgerful init`. `protected_paths` must stay above the first
/// `[section]` header: a bare key after `[global]` belongs to that table.
pub const DEFAULT_RULES: &str = r#"protected_paths = [
    "Cargo.lock",
    ".github/workflows/**",
    ".ledgerful/**"
]

[global]
mode = "analyze"
required_verifications = []
"#;

/// Historical generated default (list inside the last `[[overrides]]`). Kept
/// verbatim as the fixture for legacy-default detection; do not edit.
pub const LEGACY_DEFAULT_RULES: &str = r#"[global]
mode = "analyze"
required_verifications = []

[[overrides]]
pattern = "Cargo.toml"
mode = "review"
required_verifications = ["build"]

[[overrides]]
pattern = "src/**/*.rs"
required_verifications = ["lint", "test"]

protected_paths = [
    "Cargo.lock",
    ".github/workflows/**",
    ".ledgerful/**"
]
"#;
