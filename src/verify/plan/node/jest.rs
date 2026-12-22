//! Jest fast planner (0700): one `jest --findRelatedTests` run for each changed
//! file. Jest finds the tests that import the file; the planner reads no source.

use super::{
    Host, RELATED_STEP_TIMEOUT_SECS, REMEDY, RelatedRunner, backslash_name, file_name,
    is_default_test_name, listed, select_related, split_name,
};
use crate::impact::packet::ImpactPacket;
use crate::verify::plan::VerificationStep;
use crate::verify::runner_evidence::{jest_arguments, jest_project_gate};
use std::collections::BTreeSet;
use std::path::Path;

static JEST_RELATED: RelatedRunner = RelatedRunner {
    display: "Jest",
    settings: "Jest or Babel",
    is_config: is_jest_config_name,
    is_data_config: |name| {
        matches!(name, "jest.config.json" | "babel.config.json") || name.starts_with(".babelrc")
    },
    is_test: is_jest_test_path,
    names_ignore_case: false,
    runs_file_under_old_name: true,
};

/// `jest.config`, `jest.setup` and `babel.config`, also with a middle part such
/// as `jest.config.ci.js`. `jest.setup.test.js` is a test.
fn is_jest_config_name(name: &str) -> bool {
    let Some((stem, _ext)) = split_name(name) else {
        return false;
    };
    let parts: Vec<&str> = stem.split('.').collect();
    if matches!(parts.last(), Some(&("test" | "spec"))) {
        return false;
    }
    matches!(
        parts.as_slice(),
        ["jest", "config" | "setup", ..] | ["jest", .., "config" | "setup"] | ["babel", "config"]
    )
}

/// A `.test` or `.spec` name, or any file in `__tests__`. Jest also runs a file
/// named just `test.js` or `spec.js`, but a module can have that name too, so its
/// deletion is not taken for a deleted test.
fn is_jest_test_path(path: &str) -> bool {
    let in_folder = path
        .strip_suffix(file_name(path))
        .is_some_and(|dir| dir.split('/').any(|segment| segment == "__tests__"));
    in_folder || is_default_test_name(path)
}

pub(super) fn plan_jest_steps(
    packet: &ImpactPacket,
    repo_root: &Path,
    host: Host,
    cwd: &Path,
) -> Result<Vec<VerificationStep>, String> {
    let root = jest_project_gate(repo_root, cwd).map_err(|text| format!("{text}; {REMEDY}"))?;
    let special: BTreeSet<String> = packet
        .changes
        .iter()
        .flat_map(|change| std::iter::once(&change.path).chain(change.old_path.iter()))
        .filter_map(|path| backslash_name(path))
        .collect();
    if !special.is_empty() {
        let list = listed(&special);
        return Err(format!(
            "changed Node path(s) contain characters that node or the command line may treat specially: {list}; {REMEDY}"
        ));
    }
    let selected = select_related(packet, &root, &JEST_RELATED)?;
    match host {
        Host::Linux => {}
        Host::Windows => {
            return Err(format!(
                "fast scope does not plan Jest on a Windows host: Jest on Windows can match a changed file as a test-name pattern instead of finding its related tests, and a passing run would not show it; {REMEDY}"
            ));
        }
        Host::Other => {
            return Err(format!(
                "fast scope plans Jest only on Linux, the only host where its run and its report were both observed; {REMEDY}"
            ));
        }
    }
    let mut steps = Vec::with_capacity(selected.len());
    for (file, ordinal) in selected.iter().zip(1u32..) {
        let mut step = VerificationStep {
            command: format!("node {}", jest_arguments(file, ordinal).join(" ")),
            timeout_secs: RELATED_STEP_TIMEOUT_SECS,
            description: format!("Scoped: jest --findRelatedTests {file}"),
            shell: false,
            budget_source: None,
        };
        crate::verify::runner::stamp_auto_budget(&mut step, None);
        steps.push(step);
    }
    Ok(steps)
}
